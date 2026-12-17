// Local, lazy-loaded renderer adapter. All positions crossing the bridge use {lat, lon}.
(() => {
  const instances = (window.__nbMaps = new Map());
  const assets = new Map();
  function load(file) {
    if (!assets.has(file))
      assets.set(
        file,
        new Promise((resolve, reject) => {
          const css = file.endsWith('.css');
          const el = document.createElement(css ? 'link' : 'script');
          if (css) el.rel = 'stylesheet';
          el[css ? 'href' : 'src'] = '/vendor/map/' + file;
          el.onload = resolve;
          el.onerror = () => {
            assets.delete(file);
            reject(Error('Cannot load ' + file));
          };
          document.head.append(el);
        }),
      );
    return assets.get(file);
  }
  const osm = 'https://tile.openstreetmap.org/{z}/{x}/{y}.png';
  const credit =
    '© <a href="https://www.openstreetmap.org/copyright">OpenStreetMap contributors</a>';
  const xyz = (style) => (style.custom?.includes('{z}') ? style.custom : osm);
  const pos = (p) => [p.lon, p.lat];
  const point = (p) => ({ lat: p.lat, lon: ((p.lng + 540) % 360) - 180 });
  function vectorStyle(style) {
    if (style === 'osm' || style.custom?.includes('{z}'))
      return {
        version: 8,
        sources: {
          base: { type: 'raster', tiles: [xyz(style)], tileSize: 256, attribution: credit },
        },
        layers: [{ id: 'base', type: 'raster', source: 'base' }],
      };
    if (!style.custom) return 'https://tiles.openfreemap.org/styles/' + style;
    if (!new URL(style.custom).pathname.endsWith('.pmtiles')) return style.custom;
    return fetch('https://tiles.openfreemap.org/styles/liberty')
      .then((r) => r.json())
      .then((s) => {
        for (const src of Object.values(s.sources))
          if (src.type === 'vector') {
            delete src.tiles;
            src.url = 'pmtiles://' + style.custom;
          }
        return s;
      });
  }
  window.nbMountMap = async (id, cfg, send) => {
    const node = document.getElementById(id);
    if (!node) return;
    let map,
      gl = false,
      ready = false,
      base,
      user,
      pin,
      timer,
      observer,
      version = 0;
    let center = cfg.center,
      zoom = cfg.zoom,
      style = cfg.style;
    const layers = new Map(),
      rendered = new Map();
    const alive = () => instances.get(id) === instance && node.isConnected;
    const emit = (type, data = {}) => {
      if (alive()) send({ type, ...data });
    };
    const error = (message) => emit('Error', { message });
    // Popups created by consumers use data attributes so routing stays in the SPA.
    const action = (event) => {
      const link = event.target.closest('[data-map-route], [data-map-directions]');
      if (!link || !node.contains(link)) return;
      event.preventDefault();
      event.stopPropagation();
      const route = link.dataset.mapRoute;
      if (route?.startsWith('/') && !route.startsWith('//')) emit('Navigate', { route });
      if (link.hasAttribute('data-map-directions')) {
        const lat = Number(link.dataset.lat),
          lon = Number(link.dataset.lon);
        if (Number.isFinite(lat) && Number.isFinite(lon))
          emit('RequestDirections', { lat, lon, name: link.dataset.name || '' });
      }
    };
    node.addEventListener('click', action, true);
    const ll = (p) => (gl ? pos(p) : [p.lat, p.lon]);
    const fit = (b) =>
      map.fitBounds([ll({ lat: b.south, lon: b.west }), ll({ lat: b.north, lon: b.east })], {
        padding: gl ? 56 : [40, 40],
        maxZoom: 19,
        animate: false,
      });
    function viewport() {
      center = point(map.getCenter());
      zoom = map.getZoom();
      const b = map.getBounds(),
        edge = b.getNorthEast();
      const bounds = {
        south: b.getSouth(),
        north: b.getNorth(),
        west: b.getWest(),
        east: b.getEast(),
      };
      emit('Viewport', {
        center,
        zoom,
        bounds,
        radius_km: map.getCenter().distanceTo(edge) / 1000,
      });
    }
    function unrender(key) {
      const item = rendered.get(key);
      if (!item) return;
      rendered.delete(key);
      if (!gl) {
        item.remove();
        return;
      }
      for (const name of item) if (map.getLayer(name)) map.removeLayer(name);
      if (map.getSource(key)) map.removeSource(key);
    }
    function feature(type, key, f) {
      emit(type, {
        layer: key.slice(3),
        id: String(f.properties?.osm_id ?? f.properties?.id ?? f.id ?? '').replace(
          /^(?:osm:)?node[:/]/,
          '',
        ),
        props: {
          lon: f.geometry?.coordinates?.[0],
          lat: f.geometry?.coordinates?.[1],
          name: f.properties?.operator,
          ...f.properties,
        },
      });
    }
    function render(key) {
      if (!ready) return;
      // Redraw only the changed source. Keep its position relative to other layers.
      const active = layers.get(key);
      const previous = rendered.get(key);
      if (gl && previous && active?.data && previous.paint === JSON.stringify(active.paint)) {
        map.getSource(key).setData(active.data);
        return;
      }
      unrender(key);
      const spec = layers.get(key);
      if (!spec || (!spec.archive && !spec.data && !spec.raster)) return;
      const { data, paint, raster, archive } = spec;
      if (archive && !gl) {
        error('Camera PMTiles need WebGL. Choose a GeoJSON mirror for 2D.');
        return;
      }
      if (!gl) {
        let item;
        if (raster)
          item = L.tileLayer(raster.url, {
            opacity: raster.opacity,
            maxNativeZoom: raster.max_native_zoom,
            maxZoom: 19,
          });
        else {
          item = L.geoJSON(data, {
            style: {
              color: paint.color,
              weight: key === 'box' ? 2 : 5,
              dashArray: key === 'box' ? '6 4' : null,
            },
            pointToLayer: (f, p) => {
              const heading = f.properties?.[paint.direction_property];
              if (paint.direction_property && Number.isFinite(heading)) {
                const icon = document.createElement('div');
                icon.className = 'nb-camera';
                icon.style.transform = 'rotate(' + heading + 'deg)';
                return L.marker(p, {
                  icon: L.divIcon({ className: '', html: icon, iconSize: [16, 16] }),
                });
              }
              return L.circleMarker(p, {
                radius: paint.radius,
                color: f.properties?.highlight ? '#fbbf24' : '#fff',
                weight: f.properties?.highlight ? 4 : 2,
                fillColor: key === 'nb-events' && f.properties?.highlight ? '#059669' : paint.color,
                fillOpacity: 1,
              });
            },
            onEachFeature: (f, l) => {
              if (!key.startsWith('nb-')) return;
              l.options.bubblingMouseEvents = false;
              l.on('click', () => feature('FeatureSelect', key, f));
              l.on('mouseover', () => feature('FeatureHover', key, f));
            },
          });
          if (paint.cluster_radius)
            item = L.markerClusterGroup({
              maxClusterRadius: paint.cluster_radius,
              ...(paint.direction_property ? { disableClusteringAtZoom: 14 } : {}),
            }).addLayer(item);
        }
        rendered.set(key, item.addTo(map));
        return;
      }
      const ids = [];
      ids.paint = JSON.stringify(paint);
      rendered.set(key, ids);
      const add = (type, props) => {
        const id = key + '-' + type + ids.length;
        map.addLayer({
          id,
          type,
          source: key,
          ...(archive ? { 'source-layer': archive.layer } : {}),
          ...props,
        });
        ids.push(id);
      };
      if (raster) {
        map.addSource(key, {
          type: 'raster',
          tiles: [raster.url],
          tileSize: 256,
          maxzoom: raster.max_native_zoom,
        });
        add('raster', { paint: { 'raster-opacity': raster.opacity } });
        return;
      }
      const cluster = !!paint.cluster_radius && !archive;
      if (archive) map.addSource(key, { type: 'vector', url: 'pmtiles://' + archive.url });
      else
        map.addSource(key, {
          type: 'geojson',
          data,
          cluster,
          clusterRadius: paint.cluster_radius || 50,
          ...(paint.direction_property ? { clusterMaxZoom: 13 } : {}),
        });
      if (key === 'box')
        add('fill', { paint: { 'fill-color': paint.color, 'fill-opacity': 0.14 } });
      if (key === 'route' || key === 'box') {
        add('line', {
          paint: {
            'line-color': paint.color,
            'line-width': key === 'box' ? 2 : 5,
            ...(key === 'box' ? { 'line-dasharray': [3, 2] } : {}),
          },
        });
        return;
      }
      if (paint.direction_property) {
        const cone = 'nb-camera-cone';
        if (!map.hasImage(cone)) {
          const canvas = document.createElement('canvas');
          canvas.width = canvas.height = 96;
          const ctx = canvas.getContext('2d');
          ctx.fillStyle = 'rgba(220,38,38,0.42)';
          ctx.beginPath();
          ctx.moveTo(48, 48);
          ctx.arc(48, 48, 46, (-Math.PI * 2) / 3, -Math.PI / 3);
          ctx.fill();
          map.addImage(cone, ctx.getImageData(0, 0, 96, 96));
        }
        add('symbol', {
          minzoom: 14,
          filter: ['!=', ['get', paint.direction_property], null],
          layout: {
            'icon-image': cone,
            'icon-allow-overlap': true,
            'icon-rotation-alignment': 'map',
            'icon-rotate': ['to-number', ['get', paint.direction_property], 0],
          },
        });
      }
      add('circle', {
        paint: {
          'circle-color':
            key === 'nb-events'
              ? ['case', ['==', ['get', 'highlight'], true], '#059669', paint.color]
              : paint.color,
          'circle-radius': cluster
            ? ['case', ['has', 'point_count'], 17, paint.radius]
            : paint.radius,
          'circle-stroke-width': 2,
          'circle-stroke-color': ['case', ['==', ['get', 'highlight'], true], '#fbbf24', '#fff'],
        },
      });
      if (cluster && map.getStyle().glyphs)
        add('symbol', {
          layout: {
            'text-field': [
              'case',
              ['has', 'point_count'],
              ['to-string', ['get', 'point_count_abbreviated']],
              key === 'nb-btcmap' ? '₿' : '',
            ],
            'text-size': 12,
            'text-allow-overlap': true,
          },
          paint: { 'text-color': '#fff' },
        });
    }
    function drawMarker(p, old, color) {
      old?.remove();
      if (!p) return;
      return gl
        ? new maplibregl.Marker({ color }).setLngLat(pos(p)).addTo(map)
        : L.circleMarker(ll(p), {
            radius: 9,
            color: '#fff',
            weight: 3,
            fillColor: color,
            fillOpacity: 1,
          }).addTo(map);
    }
    function command(op, d) {
      if (op === 'destroy') {
        node.removeEventListener('click', action, true);
        instances.delete(id);
        close();
        version++;
        clearTimeout(timer);
        observer?.disconnect();
        map?.remove();
        return;
      }
      if (op === 'style') {
        if (JSON.stringify(style) !== JSON.stringify(d)) {
          style = d;
          changeStyle();
        }
        return;
      }
      if (op === 'fit') {
        if (d.length) {
          if (gl)
            map.fitBounds(
              d.reduce((bounds, p) => bounds.extend(p), new maplibregl.LngLatBounds()),
              { padding: 40, maxZoom: 15, duration: 0 },
            );
          else
            map.fitBounds(
              d.map(([lon, lat]) => [lat, lon]),
              { padding: [30, 30], maxZoom: 15 },
            );
        }
        return;
      }
      if (op === 'view') {
        if (gl) map.jumpTo({ center: pos(d[0]), zoom: d[1] });
        else map.setView(ll(d[0]), d[1]);
        return;
      }
      if (op === 'pin') {
        cfg.pin = d;
        pin = drawMarker(d, pin, '#ec4899');
        return;
      }
      if (op === 'user') {
        cfg.user = d;
        user = drawMarker(d, user, '#0284c7');
        return;
      }
      let key = op;
      if (op === 'archive') {
        key = 'nb-deflock';
        if (!gl) return error('Camera PMTiles need WebGL. Choose a GeoJSON mirror for 2D.');
        const entry = {};
        layers.set(key, entry);
        new pmtiles.PMTiles(d)
          .getMetadata()
          .then((meta) => {
            if (!alive() || layers.get(key) !== entry) return;
            const layer = meta.vector_layers?.[0]?.id;
            if (!layer) throw Error('No vector layers');
            layers.set(key, {
              archive: { url: d, layer },
              paint: { color: '#dc2626', radius: 7, direction_property: 'direction' },
            });
            render(key);
          })
          .catch(() => {
            if (alive() && layers.has(key)) error('Cannot load camera archive.');
          });
        return;
      }
      if (op === 'points') {
        d[1] = {
          type: 'FeatureCollection',
          features: d[1].map((properties) => ({
            type: 'Feature',
            properties,
            geometry: { type: 'Point', coordinates: [properties.lon, properties.lat] },
          })),
        };
      }
      if (op === 'layer' || op === 'points') {
        key = 'nb-' + d[0];
        layers.set(key, { data: d[1], paint: d[2] });
      }
      if (op === 'raster') {
        key = 'nb-' + d[0];
        layers.set(key, { raster: d[1] });
      }
      if (op === 'remove') {
        key = 'nb-' + d;
        layers.delete(key);
      }
      if (op === 'box') {
        if (d[0]) {
          const { west: w, east: e, south: s, north: n } = d[0];
          layers.set(key, {
            data: {
              type: 'Polygon',
              coordinates: [
                [
                  [w, s],
                  [e, s],
                  [e, n],
                  [w, n],
                  [w, s],
                ],
              ],
            },
            paint: { color: '#0284c7' },
          });
          fit(d[0]);
        } else layers.delete(key);
      }
      if (op === 'route') {
        if (d) {
          layers.set(key, {
            data: { type: 'LineString', coordinates: d[0] },
            paint: { color: d[1] },
          });
          const b = d[0].reduce(
            (r, [x, y]) => ({
              west: Math.min(r.west, x),
              east: Math.max(r.east, x),
              south: Math.min(r.south, y),
              north: Math.max(r.north, y),
            }),
            { west: 180, east: -180, south: 90, north: -90 },
          );
          fit(b);
        } else layers.delete(key);
      }
      render(key);
    }
    let close;
    const closed = new Promise((resolve) => {
      close = resolve;
    });
    const instance = { command, closed };
    instances.set(id, instance);
    function loaded() {
      if (!alive()) return;
      ready = true;
      rendered.clear();
      layers.forEach((_, key) => render(key));
      viewport();
    }
    function attach() {
      if (!gl) {
        const applyZoom = () => node.classList.toggle('nb-near', map.getZoom() >= 14);
        map.on('zoomend', applyZoom);
        applyZoom();
      }
      map.on('moveend', viewport);
      map.on('click', async (e) => {
        if (!ready || !cfg.interactive) return;
        const f =
          gl &&
          map
            .queryRenderedFeatures(e.point)
            .find(
              (f) =>
                layers.has(f.source) && f.source.startsWith('nb-') && !layers.get(f.source)?.raster,
            );
        if (f?.properties?.cluster && layers.get(f.source)?.data) {
          const zoom = await map
            .getSource(f.source)
            .getClusterExpansionZoom(f.properties.cluster_id);
          if (alive()) map.easeTo({ center: f.geometry.coordinates, zoom });
          return;
        }
        if (f) feature('FeatureSelect', f.source, f);
        else emit('Click', point(e.lngLat || e.latlng));
      });
      if (gl)
        map.on('mousemove', (e) => {
          if (!ready || !cfg.interactive) return;
          const f = map
            .queryRenderedFeatures(e.point)
            .find(
              (f) =>
                layers.has(f.source) && f.source.startsWith('nb-') && !layers.get(f.source)?.raster,
            );
          if (f) feature('FeatureHover', f.source, f);
        });
      observer = new ResizeObserver(() => {
        if (alive()) gl ? map.resize() : map.invalidateSize();
      });
      observer.observe(node);
      command('pin', cfg.pin);
      command('user', cfg.user);
      emit('Ready', { engine: gl ? 'MapLibre' : 'Leaflet' });
    }
    async function changeStyle() {
      const token = ++version;
      if (!gl) {
        base?.remove();
        base = L.tileLayer(xyz(style), {
          attribution: credit,
          referrerPolicy: 'origin',
          maxZoom: 19,
        }).addTo(map);
        base.bringToBack();
        if (style.custom && !style.custom.includes('{z}'))
          error('2D mode needs raster tiles. Showing OpenStreetMap.');
        return;
      }
      try {
        const next = await vectorStyle(style);
        if (alive() && version === token) {
          ready = false;
          map.setStyle(next, { diff: false });
        }
      } catch {
        error('Could not load this style. Try another basemap.');
      }
    }
    async function fallback() {
      if (!alive()) return;
      version++;
      ready = false;
      observer?.disconnect();
      clearTimeout(timer);
      map?.remove();
      map = null;
      pin = user = null;
      gl = false;
      node.replaceChildren();
      await Promise.all([
        load('leaflet.css'),
        load('MarkerCluster.css'),
        load('MarkerCluster.Default.css'),
        window.L || load('leaflet.js'),
      ]);
      if (!L.markerClusterGroup) await load('leaflet.markercluster.js');
      if (!alive()) return;
      map = L.map(node, {
        minZoom: 2,
        maxZoom: 19,
        zoomControl: false,
        dragging: cfg.interactive,
        scrollWheelZoom: cfg.interactive,
        doubleClickZoom: cfg.interactive,
        touchZoom: cfg.interactive,
      }).setView(ll(center), zoom);
      if (cfg.interactive) L.control.zoom({ position: 'bottomright' }).addTo(map);
      await changeStyle();
      attach();
      loaded();
    }
    try {
      if (!window.WebGL2RenderingContext) return fallback();
      await Promise.all([load('maplibre-gl.css'), load('maplibre-gl.js'), load('pmtiles.js')]);
      if (!alive()) return;
      if (maplibregl.supported && !maplibregl.supported()) return fallback();
      if (!window.nbTilesProtocol) {
        window.nbTilesProtocol = new pmtiles.Protocol();
        maplibregl.addProtocol('pmtiles', window.nbTilesProtocol.tile);
      }
      const initial = await vectorStyle(style);
      if (!alive()) return;
      gl = true;
      map = new maplibregl.Map({
        container: node,
        style: initial,
        center: pos(center),
        zoom,
        minZoom: 2,
        maxZoom: 19,
        interactive: cfg.interactive,
        transformRequest: (url) =>
          url.startsWith('https://tile.openstreetmap.org/')
            ? { url, referrerPolicy: 'origin' }
            : { url },
      });
      if (cfg.interactive) map.addControl(new maplibregl.NavigationControl(), 'bottom-right');
      map.on('style.load', loaded);
      map.on('error', () => {
        if (!ready) error('Map style unavailable. Choose another basemap.');
      });
      map.on('webglcontextlost', () => {
        clearTimeout(timer);
        timer = setTimeout(() => fallback().catch((e) => error(String(e))), 5000);
      });
      map.on('webglcontextrestored', () => {
        clearTimeout(timer);
        map.resize();
        map.triggerRepaint();
      });
      attach();
    } catch {
      await fallback();
    }
  };
})();
