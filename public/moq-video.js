// Lazy `@moq/watch` Live Video Player Manager for NIP-53 `moq://` streams.
// Dynamically imports `/vendor/moq-watch.esm.js` (MIT OR Apache-2.0) ONLY when a
// `moq://` live stream is actually mounted, keeping zero MoQ video bytes on the
// initial page load path.

(function () {
    if (window.moqVideoManager) {
        return;
    }

    let moqWatchModulePromise = null;
    const mountedPlayers = new Map();

    function isPublicIpv4Parts(a, b, c, d) {
        if ([a, b, c, d].some((n) => !Number.isInteger(n) || n < 0 || n > 255)) return false;
        if (a === 0 || a === 10 || a === 127) return false;
        if (a === 100 && (b & 0xc0) === 64) return false; // CGNAT 100.64.0.0/10
        if (a === 169 && b === 254) return false; // Link-local / metadata
        if (a === 172 && b >= 16 && b <= 31) return false; // RFC 1918
        if (a === 192 && b === 0 && (c === 0 || c === 2)) return false;
        if (a === 192 && b === 168) return false; // RFC 1918
        if (a === 198 && (b === 18 || b === 19)) return false;
        if (a === 198 && b === 51 && c === 100) return false;
        if (a === 203 && b === 0 && c === 113) return false;
        if (a >= 224) return false; // Multicast & reserved
        return true;
    }

    function isPublicIpv6(rawHost) {
        const ip = rawHost.replace(/^\[|\]$/g, '').toLowerCase();
        if (!ip || ip === '::' || ip === '::1') return false;
        const v4Mapped = ip.match(/^::ffff:(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
        if (v4Mapped) {
            return isPublicIpv4Parts(
                Number(v4Mapped[1]),
                Number(v4Mapped[2]),
                Number(v4Mapped[3]),
                Number(v4Mapped[4])
            );
        }
        const firstHextet = ip.split(':')[0];
        if (!firstHextet) return false;
        const val = parseInt(firstHextet, 16);
        if (Number.isNaN(val)) return false;
        if ((val & 0xfe00) === 0xfc00) return false; // ULA fc00::/7
        if ((val & 0xffc0) === 0xfe80) return false; // Link-local fe80::/10
        if ((val & 0xff00) === 0xff00) return false; // Multicast ff00::/8
        return true;
    }

    function isPublicHostname(host) {
        if (!host) return false;
        const lower = host.toLowerCase().replace(/\.$/, '');
        if (!lower || lower === 'localhost' || lower.endsWith('.localhost')) return false;
        if (lower.endsWith('.local') || lower.endsWith('.internal') || lower.endsWith('.onion')) {
            return false;
        }
        if (lower.startsWith('[') || lower.includes(':')) {
            return isPublicIpv6(lower);
        }
        const ipv4 = lower.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
        if (ipv4) {
            return isPublicIpv4Parts(
                Number(ipv4[1]),
                Number(ipv4[2]),
                Number(ipv4[3]),
                Number(ipv4[4])
            );
        }
        return lower.includes('.');
    }

    function mapMoqUrl(rawUrl) {
        if (typeof rawUrl !== 'string' || !rawUrl.trim()) {
            throw new Error('Empty MoQ stream URL');
        }
        const trimmed = rawUrl.trim();
        if (!/^moq:\/\//i.test(trimmed)) {
            throw new Error('Stream URL must use the moq:// scheme');
        }
        const httpsCandidate = 'https://' + trimmed.slice(6);
        let parsed;
        try {
            parsed = new URL(httpsCandidate);
        } catch (_e) {
            throw new Error('Malformed moq:// stream URL');
        }
        if (parsed.protocol !== 'https:') {
            throw new Error('Mapped MoQ URL must use https://');
        }
        if (parsed.username || parsed.password) {
            throw new Error('Credentials are not allowed in MoQ stream URLs');
        }
        if (!isPublicHostname(parsed.hostname)) {
            throw new Error('Private, loopback, or non-public MoQ hosts are not permitted');
        }

        // Allow optional explicit broadcast name via `?name=...` or `#broadcast`;
        // otherwise keep the full `https://host/path` relay namespace URL with empty name.
        let broadcastName = '';
        if (parsed.searchParams.has('name')) {
            broadcastName = (parsed.searchParams.get('name') || '').trim();
            parsed.searchParams.delete('name');
        } else if (parsed.hash && parsed.hash.length > 1) {
            broadcastName = decodeURIComponent(parsed.hash.slice(1)).trim();
        }
        parsed.hash = '';

        return {
            httpsUrl: parsed.toString(),
            broadcastName,
        };
    }

    async function ensureMoqWatchLoaded() {
        if (customElements.get('moq-watch')) {
            return true;
        }
        if (!moqWatchModulePromise) {
            moqWatchModulePromise = import('/vendor/moq-watch.esm.js').catch((err) => {
                moqWatchModulePromise = null;
                throw err;
            });
        }
        await moqWatchModulePromise;
        if (!customElements.get('moq-watch')) {
            throw new Error('MoQ player custom element failed to register');
        }
        return true;
    }

    function teardownEntry(containerId) {
        const existing = mountedPlayers.get(containerId);
        if (!existing) return;
        mountedPlayers.delete(containerId);
        if (existing.cleanupFns) {
            for (const fn of existing.cleanupFns) {
                try {
                    fn();
                } catch (_e) {}
            }
        }
        if (existing.element) {
            try {
                if (typeof existing.element.close === 'function') {
                    existing.element.close();
                }
            } catch (_e) {}
            try {
                existing.element.remove();
            } catch (_e) {}
        }
    }

    window.moqVideoManager = {
        isSupported() {
            const hasTransport =
                typeof window.WebTransport !== 'undefined' ||
                typeof window.WebSocket !== 'undefined';
            const hasDecoder = typeof window.VideoDecoder !== 'undefined';
            return {
                supported: hasTransport && hasDecoder,
                webTransport: typeof window.WebTransport !== 'undefined',
                webSocket: typeof window.WebSocket !== 'undefined',
                webCodecs: hasDecoder,
            };
        },

        async mount(containerId, moqUrl, options) {
            const opts = options || {};
            teardownEntry(containerId);

            if (opts.fullProxyActive) {
                return {
                    ok: false,
                    reason: 'proxy_blocked',
                    error: 'Direct MoQ / WebTransport video playback is blocked while Full SOCKS5/Tor Proxy is active to prevent IP leaks.',
                };
            }

            const cap = this.isSupported();
            if (!cap.supported) {
                return {
                    ok: false,
                    reason: 'unsupported',
                    error: 'This browser or WebView does not support WebCodecs video decoding required for MoQ live playback.',
                };
            }

            let mapped;
            try {
                mapped = mapMoqUrl(moqUrl);
            } catch (err) {
                return {
                    ok: false,
                    reason: 'invalid_url',
                    error: err && err.message ? err.message : 'Invalid moq:// URL',
                };
            }

            const container = document.getElementById(containerId);
            if (!container) {
                return {
                    ok: false,
                    reason: 'missing_container',
                    error: 'MoQ video container not mounted',
                };
            }

            try {
                await ensureMoqWatchLoaded();
            } catch (err) {
                console.warn('[MoQ Video] Failed loading @moq/watch module:', err);
                return {
                    ok: false,
                    reason: 'load_failed',
                    error:
                        'MoQ video engine unavailable in this runtime (' +
                        (err && err.message ? err.message : 'module load failed') +
                        ').',
                };
            }

            // Verify container is still connected after async module load.
            if (!container.isConnected) {
                return { ok: false, reason: 'unmounted', error: 'Player unmounted' };
            }

            container.innerHTML = '';

            const watchEl = document.createElement('moq-watch');
            watchEl.style.display = 'block';
            watchEl.style.width = '100%';
            watchEl.style.height = '100%';

            const canvas = document.createElement('canvas');
            canvas.style.width = '100%';
            canvas.style.height = '100%';
            canvas.style.objectFit = 'contain';
            canvas.style.display = 'block';
            watchEl.appendChild(canvas);

            watchEl.setAttribute('url', mapped.httpsUrl);
            if (mapped.broadcastName) {
                watchEl.setAttribute('name', mapped.broadcastName);
            }
            watchEl.setAttribute('visible', 'always');
            watchEl.setAttribute('backend', 'auto');
            if (opts.muted) {
                watchEl.setAttribute('muted', 'true');
            }
            if (opts.autoplay === false) {
                watchEl.setAttribute('paused', 'true');
            }

            const entry = {
                element: watchEl,
                canvas,
                httpsUrl: mapped.httpsUrl,
                transport: cap.webTransport ? 'WebTransport' : 'WebSocket',
                status: 'connecting',
                error: null,
                cleanupFns: [],
            };

            container.appendChild(watchEl);
            mountedPlayers.set(containerId, entry);

            // Observe connection / broadcast signals when exposed by @moq/watch 0.22.
            try {
                const connSignal = watchEl.out && watchEl.out.connection;
                if (connSignal && typeof connSignal.subscribe === 'function') {
                    const unsub = connSignal.subscribe((conn) => {
                        if (!mountedPlayers.has(containerId)) return;
                        if (conn && conn.status && typeof conn.status.peek === 'function') {
                            entry.status = String(conn.status.peek() || 'connecting');
                        } else if (conn) {
                            entry.status = 'connected';
                        }
                    });
                    if (typeof unsub === 'function') entry.cleanupFns.push(unsub);
                }
            } catch (_e) {}

            // Mark playing once canvas paints its first non-zero dimensions.
            const dimTimer = setInterval(() => {
                if (!mountedPlayers.has(containerId)) {
                    clearInterval(dimTimer);
                    return;
                }
                if (canvas.width > 0 && canvas.height > 0) {
                    entry.status = 'playing';
                    clearInterval(dimTimer);
                }
            }, 350);
            entry.cleanupFns.push(() => clearInterval(dimTimer));

            return {
                ok: true,
                transport: entry.transport,
                httpsUrl: mapped.httpsUrl,
            };
        },

        unmount(containerId) {
            teardownEntry(containerId);
            const container = document.getElementById(containerId);
            if (container) {
                container.innerHTML = '';
            }
            return true;
        },

        setMuted(containerId, muted) {
            const entry = mountedPlayers.get(containerId);
            if (!entry || !entry.element) return false;
            try {
                entry.element.muted = Boolean(muted);
                return true;
            } catch (_e) {
                return false;
            }
        },

        setPaused(containerId, paused) {
            const entry = mountedPlayers.get(containerId);
            if (!entry || !entry.element) return false;
            try {
                entry.element.paused = Boolean(paused);
                return true;
            } catch (_e) {
                return false;
            }
        },

        getStatus(containerId) {
            const entry = mountedPlayers.get(containerId);
            if (!entry) return { status: 'idle', error: null, transport: null };
            return {
                status: entry.status,
                error: entry.error,
                transport: entry.transport,
            };
        },
    };
})();
