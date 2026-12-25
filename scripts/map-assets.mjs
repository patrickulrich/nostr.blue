import { cpSync } from 'node:fs';
const copy = (pkg, files) => {
  for (const file of files) {
    const name = file.startsWith('dist/') ? file.slice(5) : pkg + '-LICENSE.txt';
    cpSync('node_modules/' + pkg + '/' + file, 'public/vendor/map/' + name, { recursive: true });
  }
};
copy('maplibre-gl', ['dist/maplibre-gl.js', 'dist/maplibre-gl.css', 'LICENSE.txt']);
copy('pmtiles', ['dist/pmtiles.js']); // Upstream BSD notice is checked in separately.
copy('leaflet', ['dist/leaflet.css', 'dist/leaflet.js', 'dist/images', 'LICENSE']);
copy('leaflet.markercluster', [
  'dist/leaflet.markercluster.js',
  'dist/MarkerCluster.Default.css',
  'dist/MarkerCluster.css',
  'MIT-LICENCE.txt',
]);
