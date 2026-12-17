// Disable console.createTask before the wasm module loads.
//
// js-sys >= 0.3.96 routes every debug-build future poll through
// console.createTask (linked async stack traces). In our workload the
// native re-entry traps with "RuntimeError: null function" soon after
// boot (first relay traffic), killing the whole runtime. Removing the
// API is a supported configuration — js-sys falls back to plain
// poll() — costing only DevTools async-stack linking.
// Release builds are unaffected either way (the integration is
// #[cfg(debug_assertions)]-gated upstream).
try { delete Console.prototype.createTask; } catch (e) {}
try { console.createTask = undefined; } catch (e) {}
