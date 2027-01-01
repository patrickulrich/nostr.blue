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
  const xyz = (style) => (style?.custom?.includes('{z}') ? style.custom : osm);
  const pos = (p) => [p.lon, p.lat];
  const point = (p) => ({ lat: p.lat, lon: ((p.lng + 540) % 360) - 180 });
  const SAFE_PACK_ID = /^[A-Za-z0-9_-]{1,64}$/;

  function isLocalOfflineUrl(rawUrl) {
    if (typeof rawUrl !== 'string' || !rawUrl) return false;
    const inner = rawUrl.startsWith('pmtiles://') ? rawUrl.slice('pmtiles://'.length) : rawUrl;
    if (inner.startsWith('nb-opfs://') || inner.startsWith('blob:') || inner.startsWith('data:')) {
      return true;
    }
    try {
      const parsed = new URL(inner, window.location.href);
      const host = (parsed.hostname || '').replace(/^\[|\]$/g, '').toLowerCase();
      return (
        (parsed.protocol === 'http:' || parsed.protocol === 'https:') &&
        (host === '127.0.0.1' || host === '::1' || host === 'localhost')
      );
    } catch {
      return false;
    }
  }

  // Browser offline map pack storage: OPFS primary with IndexedDB Blob fallback.
  const IDB_NAME = 'nostr-blue-map-packs';
  const IDB_STORE = 'packs';
  function openIdb() {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open(IDB_NAME, 1);
      req.onupgradeneeded = () => {
        if (!req.result.objectStoreNames.contains(IDB_STORE)) {
          req.result.createObjectStore(IDB_STORE);
        }
      };
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error || Error('IndexedDB unavailable'));
    });
  }
  async function idbPut(id, blob) {
    const db = await openIdb();
    return new Promise((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, 'readwrite');
      tx.objectStore(IDB_STORE).put(blob, id);
      tx.oncomplete = () => { db.close(); resolve(); };
      tx.onerror = () => { db.close(); reject(tx.error || Error('IDB write failed')); };
    });
  }
  async function idbGet(id) {
    const db = await openIdb();
    return new Promise((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, 'readonly');
      const req = tx.objectStore(IDB_STORE).get(id);
      req.onsuccess = () => { db.close(); resolve(req.result || null); };
      req.onerror = () => { db.close(); reject(req.error || Error('IDB read failed')); };
    });
  }
  async function idbDelete(id) {
    try {
      const db = await openIdb();
      await new Promise((resolve, reject) => {
        const tx = db.transaction(IDB_STORE, 'readwrite');
        tx.objectStore(IDB_STORE).delete(id);
        tx.oncomplete = () => { db.close(); resolve(); };
        tx.onerror = () => { db.close(); reject(tx.error); };
      });
    } catch {}
  }
  async function openOpfsDir(create = false) {
    if (!navigator.storage?.getDirectory) return null;
    try {
      const root = await navigator.storage.getDirectory();
      return await root.getDirectoryHandle('nostr-blue-maps', { create });
    } catch {
      return null;
    }
  }
  async function readStoredPackBlob(id) {
    if (!SAFE_PACK_ID.test(id)) throw Error('Invalid offline pack ID');
    const dir = await openOpfsDir(false);
    if (dir) {
      try {
        const fh = await dir.getFileHandle(id + '.pmtiles');
        return await fh.getFile();
      } catch {}
    }
    const blob = await idbGet(id);
    if (blob) return blob;
    throw Error('Offline map pack not found on this device.');
  }
  function decodeBase64(b64) {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return bytes;
  }
  const activeWriters = new Map();
  window.nbMapStorage = {
    async beginWrite(id) {
      if (!SAFE_PACK_ID.test(id)) throw Error('Invalid pack ID');
      try { await navigator.storage?.persist?.(); } catch {}
      const dir = await openOpfsDir(true);
      if (dir) {
        try {
          const fh = await dir.getFileHandle(id + '.pmtiles', { create: true });
          if (typeof fh.createWritable === 'function') {
            const writable = await fh.createWritable();
            activeWriters.set(id, { kind: 'opfs', writable });
            return 'opfs';
          }
        } catch {}
      }
      activeWriters.set(id, { kind: 'idb', chunks: [] });
      return 'idb';
    },
    async appendChunk(id, b64) {
      const w = activeWriters.get(id);
      if (!w) throw Error('No active write for pack');
      const bytes = decodeBase64(b64);
      if (w.kind === 'opfs') await w.writable.write(bytes);
      else w.chunks.push(bytes);
    },
    async finishWrite(id) {
      const w = activeWriters.get(id);
      if (!w) throw Error('No active write for pack');
      activeWriters.delete(id);
      if (w.kind === 'opfs') await w.writable.close();
      else await idbPut(id, new Blob(w.chunks, { type: 'application/vnd.pmtiles' }));
      window.nbTilesProtocol?.tiles?.delete('nb-opfs://' + id);
    },
    async abortWrite(id) {
      const w = activeWriters.get(id);
      activeWriters.delete(id);
      if (w?.kind === 'opfs') {
        try { await w.writable.abort(); } catch {}
      }
      await this.deletePack(id);
    },
    async deletePack(id) {
      if (!SAFE_PACK_ID.test(id)) return;
      window.nbTilesProtocol?.tiles?.delete('nb-opfs://' + id);
      const dir = await openOpfsDir(false);
      if (dir) {
        try { await dir.removeEntry(id + '.pmtiles'); } catch {}
      }
      await idbDelete(id);
    },
  };

  class OpfsSource {
    constructor(id) {
      this.id = id;
      this.blobPromise = null;
    }
    getKey() {
      return 'nb-opfs://' + this.id;
    }
    async getBlob() {
      if (!this.blobPromise) this.blobPromise = readStoredPackBlob(this.id);
      return this.blobPromise;
    }
    async getBytes(offset, length) {
      const blob = await this.getBlob();
      const end = Math.min(blob.size, offset + length);
      return {
        data: await blob.slice(offset, end).arrayBuffer(),
        etag: String(blob.size),
      };
    }
  }

  function openPmtilesArchive(url) {
    if (url.startsWith('nb-opfs://')) {
      const id = url.slice('nb-opfs://'.length);
      const archive = new pmtiles.PMTiles(new OpfsSource(id));
      window.nbTilesProtocol?.add(archive);
      return archive;
    }
    let archive = window.nbTilesProtocol?.get(url);
    if (!archive) {
      archive = new pmtiles.PMTiles(url);
      window.nbTilesProtocol?.add(archive);
    }
    return archive;
  }

  // Zero-network style synthesizer for local/custom PMTiles archives (supports
  // Raster, Protomaps vector schema, OpenMapTiles vector schema, and generic MVT).
  async function offlinePmtilesStyle(pmtilesUrl, dark) {
    const archive = openPmtilesArchive(pmtilesUrl);
    const header = await archive.getHeader();
    let meta = {};
    try { meta = (await archive.getMetadata()) || {}; } catch {}
    const attr = meta.attribution || credit;
    const p = dark
      ? {
          bg: '#0f172a',
          earth: '#111827',
          water: '#0c2d48',
          park: '#14332a',
          landuse: '#1e293b',
          building: '#1f2937',
          buildingLine: '#334155',
          roadMinor: '#334155',
          roadMid: '#475569',
          roadMajor: '#64748b',
          highway: '#d97706',
          boundary: '#64748b',
          aeroway: '#334155',
          fallback: '#38bdf8',
        }
      : {
          bg: '#f1f5f9',
          earth: '#f8fafc',
          water: '#a5d8ff',
          park: '#d3f9d8',
          landuse: '#e9ecef',
          building: '#dee2e6',
          buildingLine: '#ced4da',
          roadMinor: '#ffffff',
          roadMid: '#f8f9fa',
          roadMajor: '#ffd8a8',
          highway: '#ffa94d',
          boundary: '#868e96',
          aeroway: '#e2e8f0',
          fallback: '#0284c7',
        };
    if (header.tileType >= 2 && header.tileType <= 5) {
      return {
        version: 8,
        sources: {
          offline: {
            type: 'raster',
            url: 'pmtiles://' + pmtilesUrl,
            tileSize: 256,
            minzoom: header.minZoom,
            maxzoom: header.maxZoom,
            attribution: attr,
          },
        },
        layers: [
          { id: 'nb-bg', type: 'background', paint: { 'background-color': p.bg } },
          { id: 'nb-offline-raster', type: 'raster', source: 'offline' },
        ],
      };
    }
    const vectorLayers = Array.isArray(meta.vector_layers) ? meta.vector_layers : [];
    const ids = new Set(vectorLayers.map((l) => l.id));
    const layers = [{ id: 'nb-bg', type: 'background', paint: { 'background-color': p.bg } }];
    if (ids.has('earth') || ids.has('roads')) {
      if (ids.has('earth'))
        layers.push({ id: 'nb-earth', type: 'fill', source: 'offline', 'source-layer': 'earth', paint: { 'fill-color': p.earth } });
      if (ids.has('landuse'))
        layers.push({ id: 'nb-landuse', type: 'fill', source: 'offline', 'source-layer': 'landuse', paint: { 'fill-color': p.park, 'fill-opacity': 0.55 } });
      if (ids.has('water'))
        layers.push({ id: 'nb-water', type: 'fill', source: 'offline', 'source-layer': 'water', paint: { 'fill-color': p.water } });
      if (ids.has('physical_line'))
        layers.push({ id: 'nb-waterway', type: 'line', source: 'offline', 'source-layer': 'physical_line', paint: { 'line-color': p.water, 'line-width': 1.2 } });
      if (ids.has('buildings'))
        layers.push({ id: 'nb-buildings', type: 'fill', source: 'offline', 'source-layer': 'buildings', minzoom: 12, paint: { 'fill-color': p.building, 'fill-outline-color': p.buildingLine } });
      if (ids.has('roads')) {
        layers.push(
          { id: 'nb-roads-minor', type: 'line', source: 'offline', 'source-layer': 'roads', paint: { 'line-color': p.roadMinor, 'line-width': ['interpolate', ['linear'], ['zoom'], 8, 0.5, 14, 2.2] } },
          { id: 'nb-roads-major', type: 'line', source: 'offline', 'source-layer': 'roads', filter: ['in', ['get', 'pmap:kind'], ['literal', ['major_road', 'medium_road']]], paint: { 'line-color': p.roadMajor, 'line-width': ['interpolate', ['linear'], ['zoom'], 6, 0.8, 14, 3.5] } },
          { id: 'nb-roads-highway', type: 'line', source: 'offline', 'source-layer': 'roads', filter: ['==', ['get', 'pmap:kind'], 'highway'], paint: { 'line-color': p.highway, 'line-width': ['interpolate', ['linear'], ['zoom'], 5, 1.2, 14, 4.8] } },
        );
      }
      if (ids.has('transit'))
        layers.push({ id: 'nb-transit', type: 'line', source: 'offline', 'source-layer': 'transit', paint: { 'line-color': p.boundary, 'line-width': 1, 'line-dasharray': [2, 2] } });
      if (ids.has('boundaries'))
        layers.push({ id: 'nb-boundaries', type: 'line', source: 'offline', 'source-layer': 'boundaries', paint: { 'line-color': p.boundary, 'line-width': 1, 'line-dasharray': [3, 2] } });
    } else if (ids.has('transportation') || ids.has('water') || ids.has('landcover')) {
      if (ids.has('landcover'))
        layers.push({ id: 'nb-landcover', type: 'fill', source: 'offline', 'source-layer': 'landcover', paint: { 'fill-color': p.park, 'fill-opacity': 0.45 } });
      if (ids.has('landuse'))
        layers.push({ id: 'nb-landuse', type: 'fill', source: 'offline', 'source-layer': 'landuse', paint: { 'fill-color': p.landuse, 'fill-opacity': 0.5 } });
      if (ids.has('park'))
        layers.push({ id: 'nb-park', type: 'fill', source: 'offline', 'source-layer': 'park', paint: { 'fill-color': p.park, 'fill-opacity': 0.65 } });
      if (ids.has('water'))
        layers.push({ id: 'nb-water', type: 'fill', source: 'offline', 'source-layer': 'water', paint: { 'fill-color': p.water } });
      if (ids.has('waterway'))
        layers.push({ id: 'nb-waterway', type: 'line', source: 'offline', 'source-layer': 'waterway', paint: { 'line-color': p.water, 'line-width': 1.2 } });
      if (ids.has('aeroway'))
        layers.push({ id: 'nb-aeroway', type: 'fill', source: 'offline', 'source-layer': 'aeroway', paint: { 'fill-color': p.aeroway } });
      if (ids.has('building'))
        layers.push({ id: 'nb-building', type: 'fill', source: 'offline', 'source-layer': 'building', minzoom: 12, paint: { 'fill-color': p.building, 'fill-outline-color': p.buildingLine } });
      if (ids.has('transportation')) {
        layers.push(
          { id: 'nb-roads-minor', type: 'line', source: 'offline', 'source-layer': 'transportation', paint: { 'line-color': p.roadMinor, 'line-width': ['interpolate', ['linear'], ['zoom'], 8, 0.5, 14, 2.2] } },
          { id: 'nb-roads-major', type: 'line', source: 'offline', 'source-layer': 'transportation', filter: ['in', ['get', 'class'], ['literal', ['primary', 'secondary', 'tertiary', 'trunk']]], paint: { 'line-color': p.roadMajor, 'line-width': ['interpolate', ['linear'], ['zoom'], 6, 0.8, 14, 3.5] } },
          { id: 'nb-roads-motorway', type: 'line', source: 'offline', 'source-layer': 'transportation', filter: ['==', ['get', 'class'], 'motorway'], paint: { 'line-color': p.highway, 'line-width': ['interpolate', ['linear'], ['zoom'], 5, 1.2, 14, 4.8] } },
        );
      }
      if (ids.has('boundary'))
        layers.push({ id: 'nb-boundary', type: 'line', source: 'offline', 'source-layer': 'boundary', paint: { 'line-color': p.boundary, 'line-width': 1, 'line-dasharray': [3, 2] } });
    } else {
      for (const vl of vectorLayers) {
        layers.push(
          { id: 'nb-fill-' + vl.id, type: 'fill', source: 'offline', 'source-layer': vl.id, filter: ['==', ['geometry-type'], 'Polygon'], paint: { 'fill-color': p.landuse, 'fill-opacity': 0.5, 'fill-outline-color': p.boundary } },
          { id: 'nb-line-' + vl.id, type: 'line', source: 'offline', 'source-layer': vl.id, filter: ['==', ['geometry-type'], 'LineString'], paint: { 'line-color': p.roadMajor, 'line-width': 1.5 } },
          { id: 'nb-pt-' + vl.id, type: 'circle', source: 'offline', 'source-layer': vl.id, filter: ['==', ['geometry-type'], 'Point'], paint: { 'circle-color': p.fallback, 'circle-radius': 3 } },
        );
      }
    }
    return {
      version: 8,
      sources: {
        offline: {
          type: 'vector',
          url: 'pmtiles://' + pmtilesUrl,
          minzoom: header.minZoom,
          maxzoom: header.maxZoom,
          attribution: attr,
        },
      },
      layers,
    };
  }

  function vectorStyle(style, dark, offlineOnly = false) {
    if (style?.offline_url) {
      if (offlineOnly && !isLocalOfflineUrl(style.offline_url)) {
        throw Error('Blocked external map pack URL while offline-only mode is active.');
      }
      return offlinePmtilesStyle(style.offline_url, dark);
    }
    if (offlineOnly) {
      throw Error('Online map tiles are disabled while offline-only mode is active.');
    }
    if (style === 'osm' || style?.custom?.includes('{z}'))
      return {
        version: 8,
        sources: {
          base: { type: 'raster', tiles: [xyz(style)], tileSize: 256, attribution: credit },
        },
        layers: [{ id: 'base', type: 'raster', source: 'base' }],
      };
    if (!style?.custom) return 'https://tiles.openfreemap.org/styles/' + style;
    if (!new URL(style.custom).pathname.endsWith('.pmtiles')) return style.custom;
    return offlinePmtilesStyle(style.custom, dark);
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
      pendingFit = null,
      pendingBounds = null,
      version = 0;
    let center = cfg.center,
      zoom = cfg.zoom,
      style = cfg.style,
      dark = Boolean(cfg.dark),
      offlineOnly = Boolean(cfg.offline_only);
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
    const fit = (b) => {
      if (!map) {
        pendingBounds = b;
        return;
      }
      pendingBounds = null;
      map.fitBounds([ll({ lat: b.south, lon: b.west }), ll({ lat: b.north, lon: b.east })], {
        padding: gl ? 56 : [40, 40],
        maxZoom: 19,
        animate: false,
      });
    };
    function viewport() {
      // A deferred Leaflet resize can fire after the route has unmounted.
      if (!alive() || !map) return;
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
    let hovered = '';
    function clearHover() {
      if (!hovered) return;
      hovered = '';
      emit('FeatureHover', { layer: '', id: '' });
    }
    function feature(type, key, f) {
      const raw = String(f.properties?.osm_id ?? f.properties?.id ?? f.id ?? '');
      // Only the camera inspector expects a bare node number. Guides and POIs
      // keep the element type so ways and nodes with the same number stay distinct.
      const id = key === 'nb-deflock' ? raw.replace(/^(?:osm:)?node[:/]/, '') : raw;
      if (type === 'FeatureHover') {
        if (hovered === key + ':' + id) return;
        hovered = key + ':' + id;
      }
      emit(type, {
        layer: key.slice(3),
        id,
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
              l.on('mouseout', clearHover);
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
      if (!p || !map) return;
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
        map?.off('moveend', viewport);
        map?.remove();
        return;
      }
      if (op === 'style') {
        const nextStyle = d && typeof d === 'object' && 'style' in d ? d.style : d;
        const nextDark = d && typeof d === 'object' && 'dark' in d ? Boolean(d.dark) : dark;
        const nextOfflineOnly =
          d && typeof d === 'object' && 'offline_only' in d ? Boolean(d.offline_only) : offlineOnly;
        if (
          JSON.stringify(style) !== JSON.stringify(nextStyle) ||
          dark !== nextDark ||
          offlineOnly !== nextOfflineOnly
        ) {
          style = nextStyle;
          dark = nextDark;
          offlineOnly = nextOfflineOnly;
          changeStyle();
        }
        return;
      }
      if (op === 'fit') {
        if (d.length) {
          if (!map) {
            pendingFit = d;
            return;
          }
          pendingFit = null;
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
        center = d[0];
        zoom = d[1];
        if (!map) return;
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
        if (offlineOnly && !isLocalOfflineUrl(d)) {
          return error('Online camera archives are disabled while offline-only mode is active.');
        }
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
        if (offlineOnly && !isLocalOfflineUrl(d?.[1]?.url)) {
          return error('Online raster overlays are disabled while offline-only mode is active.');
        }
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
                layers.has(f.source) &&
                f.source.startsWith('nb-') &&
                !layers.get(f.source)?.raster &&
                !f.properties?.cluster,
            );
          if (f) feature('FeatureHover', f.source, f);
          else clearHover();
        });
      observer = new ResizeObserver(() => {
        if (alive()) gl ? map.resize() : map.invalidateSize();
      });
      observer.observe(node);
      command('pin', cfg.pin);
      command('user', cfg.user);
      if (pendingFit) command('fit', pendingFit);
      else if (pendingBounds) fit(pendingBounds);
      emit('Ready', { engine: gl ? 'MapLibre' : 'Leaflet' });
    }
    async function changeStyle() {
      const token = ++version;
      if (!gl) {
        base?.remove();
        base = null;
        const pmUrl =
          style?.offline_url ||
          (!offlineOnly && style?.custom && !style.custom.includes('{z}') && style.custom.includes('.pmtiles')
            ? style.custom
            : null);
        if (pmUrl) {
          if (offlineOnly && !isLocalOfflineUrl(pmUrl)) {
            error('Online map packs are disabled while offline-only mode is active.');
            return;
          }
          try {
            await load('pmtiles.js');
            const archive = openPmtilesArchive(pmUrl);
            const hdr = await archive.getHeader();
            if (!alive() || version !== token) return;
            if (hdr.tileType >= 2 && hdr.tileType <= 5) {
              base = pmtiles
                .leafletRasterLayer(archive, { attribution: credit, maxZoom: 19 })
                .addTo(map);
              base.bringToBack();
              return;
            }
            error('Offline vector map packs need WebGL. Use a raster .pmtiles pack in 2D mode.');
          } catch {
            error('Could not load offline map pack in 2D mode.');
          }
          // Never fall through from an offline/PMTiles pack to clearnet OpenStreetMap tiles.
          return;
        }
        if (offlineOnly) {
          error('Online map tiles are disabled while offline-only mode is active. Select an offline map pack.');
          return;
        }
        base = L.tileLayer(xyz(style), {
          attribution: credit,
          referrerPolicy: 'origin',
          maxZoom: 19,
        }).addTo(map);
        base.bringToBack();
        if (style?.custom && !style.custom.includes('{z}') && !pmUrl)
          error('2D mode needs raster tiles. Showing OpenStreetMap.');
        return;
      }
      try {
        const next = await vectorStyle(style, dark, offlineOnly);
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
      map?.off('moveend', viewport);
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
      const initial = await vectorStyle(style, dark, offlineOnly);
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
        transformRequest: (url) => {
          if (offlineOnly && !isLocalOfflineUrl(url)) {
            throw Error('Blocked external map request while offline-only mode is active');
          }
          return url.startsWith('https://tile.openstreetmap.org/')
            ? { url, referrerPolicy: 'origin' }
            : { url };
        },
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
