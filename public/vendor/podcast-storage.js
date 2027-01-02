/**
 * Browser OPFS offline audio storage for nostr.blue (Web WASM).
 *
 * Stores user-initiated manual audio downloads (podcasts, music, scripture)
 * directly in the Origin Private File System (OPFS) using direct CORS fetch().
 * Never proxies media through the NIP-98 worker.
 */
(function () {
    if (window.podcastStorage) {
        return;
    }

    const DIR_NAME = 'nostr-blue-audio';
    const MANIFEST_FILE = 'manifest.json';
    const MAX_WEB_DOWNLOAD_BYTES = 512 * 1024 * 1024; // 512 MiB per file cap

    async function getRootDir() {
        if (!navigator.storage || typeof navigator.storage.getDirectory !== 'function') {
            throw new Error('OPFS is not supported in this browser');
        }
        const root = await navigator.storage.getDirectory();
        return await root.getDirectoryHandle(DIR_NAME, { create: true });
    }

    function safeFileName(id) {
        let hash = 2166136261;
        for (let i = 0; i < id.length; i++) {
            hash ^= id.charCodeAt(i);
            hash = Math.imul(hash, 16777619) >>> 0;
        }
        const clean = id.replace(/[^a-zA-Z0-9._-]/g, '_').slice(0, 64);
        return `${clean}-${hash.toString(16).padStart(8, '0')}.bin`;
    }

    const storage = {
        activeUrls: new Map(),
        abortControllers: new Map(),
        progress: {},

        isSupported() {
            return Boolean(
                typeof navigator !== 'undefined' &&
                navigator.storage &&
                typeof navigator.storage.getDirectory === 'function'
            );
        },

        async readManifest() {
            if (!this.isSupported()) {
                return { items: [] };
            }
            try {
                const dir = await getRootDir();
                const handle = await dir.getFileHandle(MANIFEST_FILE);
                const file = await handle.getFile();
                const text = await file.text();
                const parsed = JSON.parse(text);
                if (parsed && Array.isArray(parsed.items)) {
                    return parsed;
                }
            } catch (_) {
                // No manifest yet.
            }
            return { items: [] };
        },

        async writeManifest(manifest) {
            const dir = await getRootDir();
            const handle = await dir.getFileHandle(MANIFEST_FILE, { create: true });
            const writable = await handle.createWritable();
            await writable.write(JSON.stringify(manifest));
            await writable.close();
        },

        async listItemsJson() {
            const manifest = await this.readManifest();
            let usedBytes = 0;
            for (const item of manifest.items) {
                usedBytes += Number(item.bytes_downloaded || 0);
            }
            return JSON.stringify({
                supported: this.isSupported(),
                items: manifest.items,
                used_bytes: usedBytes,
            });
        },

        async getEstimateJson() {
            if (!navigator.storage || typeof navigator.storage.estimate !== 'function') {
                return JSON.stringify({ usage: 0, quota: 0 });
            }
            try {
                const est = await navigator.storage.estimate();
                return JSON.stringify({
                    usage: Number(est.usage || 0),
                    quota: Number(est.quota || 0),
                });
            } catch (_) {
                return JSON.stringify({ usage: 0, quota: 0 });
            }
        },

        cancel(id) {
            const ctrl = this.abortControllers.get(id);
            if (ctrl) {
                try {
                    ctrl.abort();
                } catch (_) {}
                this.abortControllers.delete(id);
            }
            delete this.progress[id];
        },

        async download(id, url, itemJson) {
            if (!this.isSupported()) {
                return JSON.stringify({
                    ok: false,
                    error: 'Browser offline storage (OPFS) is unavailable in this browser.',
                });
            }
            const fileName = safeFileName(id);
            const controller = new AbortController();
            this.abortControllers.set(id, controller);
            this.progress[id] = { downloaded: 0, total: null };

            try {
                let response;
                try {
                    response = await fetch(url, {
                        mode: 'cors',
                        credentials: 'omit',
                        signal: controller.signal,
                    });
                } catch (fetchErr) {
                    if (controller.signal.aborted) {
                        return JSON.stringify({ ok: false, cancelled: true, error: 'Cancelled' });
                    }
                    return JSON.stringify({
                        ok: false,
                        cors_blocked: true,
                        error: 'Blocked by publisher CORS policy — use the desktop or Android app for unrestricted offline downloads.',
                    });
                }

                if (!response.ok) {
                    return JSON.stringify({
                        ok: false,
                        error: `HTTP ${response.status} ${response.statusText || ''}`.trim(),
                    });
                }

                const contentLengthHeader = response.headers.get('content-length');
                const contentType = response.headers.get('content-type') || 'audio/mpeg';
                const total = contentLengthHeader ? parseInt(contentLengthHeader, 10) : null;
                if (total && total > MAX_WEB_DOWNLOAD_BYTES) {
                    return JSON.stringify({
                        ok: false,
                        error: 'File exceeds browser download limit (512 MiB).',
                    });
                }
                this.progress[id] = { downloaded: 0, total: Number.isFinite(total) ? total : null };

                const dir = await getRootDir();
                const fileHandle = await dir.getFileHandle(fileName, { create: true });
                const writable = await fileHandle.createWritable();
                let downloaded = 0;

                try {
                    if (response.body && typeof response.body.getReader === 'function') {
                        const reader = response.body.getReader();
                        while (true) {
                            const { done, value } = await reader.read();
                            if (done) break;
                            if (value) {
                                downloaded += value.byteLength;
                                if (downloaded > MAX_WEB_DOWNLOAD_BYTES) {
                                    throw new Error('File exceeded browser download limit (512 MiB).');
                                }
                                await writable.write(value);
                                this.progress[id] = {
                                    downloaded,
                                    total: Number.isFinite(total) ? total : null,
                                };
                            }
                        }
                    } else {
                        const buf = await response.arrayBuffer();
                        downloaded = buf.byteLength;
                        if (downloaded > MAX_WEB_DOWNLOAD_BYTES) {
                            throw new Error('File exceeded browser download limit (512 MiB).');
                        }
                        await writable.write(buf);
                    }
                    await writable.close();
                } catch (writeErr) {
                    try {
                        await writable.abort();
                    } catch (_) {}
                    try {
                        await dir.removeEntry(fileName);
                    } catch (_) {}
                    if (controller.signal.aborted) {
                        return JSON.stringify({ ok: false, cancelled: true, error: 'Cancelled' });
                    }
                    throw writeErr;
                }

                const item = JSON.parse(itemJson);
                item.status = 'Completed';
                item.file_path = fileName;
                item.bytes_downloaded = downloaded;
                item.bytes_total = Number.isFinite(total) ? total : downloaded;
                item.completed_at = Math.floor(Date.now() / 1000);
                item.error = null;
                item.mime_type = contentType;

                const manifest = await this.readManifest();
                const idx = manifest.items.findIndex((x) => x.id === id);
                if (idx >= 0) {
                    manifest.items[idx] = item;
                } else {
                    manifest.items.push(item);
                }
                await this.writeManifest(manifest);

                return JSON.stringify({
                    ok: true,
                    file_path: fileName,
                    bytes_downloaded: downloaded,
                    bytes_total: item.bytes_total,
                    completed_at: item.completed_at,
                });
            } catch (e) {
                return JSON.stringify({
                    ok: false,
                    error: (e && e.message) ? String(e.message) : 'Download failed',
                });
            } finally {
                this.abortControllers.delete(id);
                delete this.progress[id];
            }
        },

        getProgressJson(id) {
            const p = this.progress[id];
            return p ? JSON.stringify(p) : null;
        },

        async getBlobUrl(id) {
            if (!this.isSupported()) {
                return null;
            }
            if (this.activeUrls.has(id)) {
                return this.activeUrls.get(id);
            }
            try {
                const manifest = await this.readManifest();
                const item = manifest.items.find((x) => x.id === id);
                const fileName = (item && item.file_path) || safeFileName(id);
                const dir = await getRootDir();
                const handle = await dir.getFileHandle(fileName);
                const file = await handle.getFile();
                const blob = item && item.mime_type
                    ? new Blob([file], { type: item.mime_type })
                    : file;
                const url = URL.createObjectURL(blob);
                this.activeUrls.set(id, url);
                return url;
            } catch (_) {
                return null;
            }
        },

        revokeBlobUrl(id) {
            const url = this.activeUrls.get(id);
            if (url) {
                try {
                    URL.revokeObjectURL(url);
                } catch (_) {}
                this.activeUrls.delete(id);
            }
        },

        async deleteItem(id) {
            this.cancel(id);
            this.revokeBlobUrl(id);
            if (!this.isSupported()) {
                return true;
            }
            try {
                const manifest = await this.readManifest();
                const existing = manifest.items.find((x) => x.id === id);
                const fileName = (existing && existing.file_path) || safeFileName(id);
                const dir = await getRootDir();
                try {
                    await dir.removeEntry(fileName);
                } catch (_) {}
                manifest.items = manifest.items.filter((x) => x.id !== id);
                await this.writeManifest(manifest);
                return true;
            } catch (_) {
                return false;
            }
        },

        async clearAll() {
            for (const id of Array.from(this.abortControllers.keys())) {
                this.cancel(id);
            }
            for (const id of Array.from(this.activeUrls.keys())) {
                this.revokeBlobUrl(id);
            }
            if (!this.isSupported()) {
                return true;
            }
            try {
                const dir = await getRootDir();
                for await (const [name] of dir.entries()) {
                    try {
                        await dir.removeEntry(name, { recursive: true });
                    } catch (_) {}
                }
                return true;
            } catch (_) {
                return false;
            }
        },
    };

    window.podcastStorage = storage;
})();
