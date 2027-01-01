/**
 * HLS Manager for Radio Streams
 * Lazy-loads hls.js and provides a unified interface for both HLS and native audio playback
 */
window.hlsManager = window.hlsManager || {
    instances: new Map(),
    pendingTimeouts: new Map(),
    recoveryTimers: new Map(),
    pendingResolves: new Map(),
    hlsLoaded: false,
    hlsLoading: null,
    nowPlaying: null, // Current HLS metadata {title, artist}
    nowPlayingElementId: null, // Track which media element owns nowPlaying
    activeAttachMap: new Map(), // Track active attach operations per elementId

    /**
     * Lazy load vendored hls.js locally (zero clearnet CDN requests).
     */
    async loadHls() {
        if (window.Hls) {
            this.hlsLoaded = true;
            return;
        }

        // Return existing promise if already loading
        if (this.hlsLoading) {
            return this.hlsLoading;
        }

        this.hlsLoading = new Promise((resolve, reject) => {
            const script = document.createElement('script');
            script.src = '/vendor/hls.min.js';
            script.integrity = 'sha384-OYXwUsBNRex9vwWB4Qxhv5BJQXmysScivKT6Q/AC3xiCOcczxtUcVMrTZ4DbM7M2';

            let timeoutId = null;

            const cleanup = () => {
                if (timeoutId) {
                    clearTimeout(timeoutId);
                    timeoutId = null;
                }
                script.onload = null;
                script.onerror = null;
            };

            script.onload = () => {
                cleanup();
                console.log('[HLS Manager] hls.js loaded');
                this.hlsLoaded = true;
                resolve({ type: 'success' });
            };

            script.onerror = () => {
                cleanup();
                script.remove();
                this.hlsLoading = null;
                this.hlsLoaded = false;
                reject(new Error('Failed to load hls.js'));
            };

            // Add timeout to prevent hanging on CDN stall
            timeoutId = setTimeout(() => {
                cleanup();
                script.remove();
                this.hlsLoading = null;
                this.hlsLoaded = false;
                reject(new Error('Timeout loading hls.js from CDN'));
            }, 10000);

            document.head.appendChild(script);
        });

        return this.hlsLoading;
    },

    /**
     * Check if URL is an HLS stream
     */
    isHlsUrl(url) {
        if (!url) return false;
        try {
            const parsed = new URL(url, window.location.origin);
            // Case-insensitive check to match fallback behavior
            return parsed.pathname.toLowerCase().endsWith('.m3u8');
        } catch {
            // Fallback for invalid URLs: check if path portion ends with .m3u8
            return /\.m3u8(\?|#|$)/i.test(url);
        }
    },

    /**
     * Check whether the browser exposes Media Source Extensions (MSE / ManagedMediaSource)
     * so hls.js can run. Legacy iOS Safari returns false and fast-paths to native HLS.
     */
    hasMseSupport() {
        return (
            typeof MediaSource !== 'undefined' ||
            typeof ManagedMediaSource !== 'undefined' ||
            typeof WebKitMediaSource !== 'undefined'
        );
    },

    /**
     * Check whether a media element advertises native HLS playback support.
     */
    canPlayNativeHls(element) {
        return Boolean(
            element &&
            typeof element.canPlayType === 'function' &&
            (
                element.canPlayType('application/vnd.apple.mpegurl') ||
                element.canPlayType('application/x-mpegURL')
            )
        );
    },

    clearRecoveryTimer(elementId) {
        const timer = this.recoveryTimers.get(elementId);
        if (timer) {
            clearTimeout(timer);
            this.recoveryTimers.delete(elementId);
        }
    },

    clearPendingAttach(elementId, clearResolve = true) {
        const pendingTimeout = this.pendingTimeouts.get(elementId);
        if (pendingTimeout) {
            clearTimeout(pendingTimeout);
            this.pendingTimeouts.delete(elementId);
        }
        this.clearRecoveryTimer(elementId);
        if (clearResolve) {
            this.pendingResolves.delete(elementId);
        }
    },

    /**
     * Explicitly attach an HLS stream via browser native HLS (used as fallback when MSE
     * is unavailable, CDN load fails, or an MSE stream stalls on broken track timestamps).
     */
    attachNativeFallback(elementId, streamUrl) {
        const element = document.getElementById(elementId);
        if (!element || !(element instanceof HTMLMediaElement)) {
            return {
                type: 'error',
                url: streamUrl,
                error: 'Media element not found or not a HTMLMediaElement: ' + elementId
            };
        }
        if (!this.canPlayNativeHls(element)) {
            return {
                type: 'error',
                url: streamUrl,
                error: 'Native HLS not supported in this browser'
            };
        }
        console.log('[HLS Manager] Using native HLS fallback for:', streamUrl);
        this.detach(elementId);
        element.src = streamUrl;
        return { type: 'native-hls', backend: 'native-hls', url: streamUrl };
    },

    settlePendingAttach(elementId, result, attachId) {
        const pending = this.pendingResolves.get(elementId);
        if (pending && pending.attachId === attachId) {
            this.pendingResolves.delete(elementId);
            pending.resolve(result);
        }
    },

    /**
     * Attach stream to audio or video element
     * Handles both HLS and native playback automatically.
     * `options`: optional `{ mode?: 'radio' | 'live-video' | 'vod' }`
     */
    async attachToMedia(elementId, streamUrl, options = {}) {
        const element = document.getElementById(elementId);
        if (!element || !(element instanceof HTMLMediaElement)) {
            return {
                type: 'error',
                url: streamUrl,
                error: 'Media element not found or not a HTMLMediaElement: ' + elementId
            };
        }

        const isHls = Boolean(options && options.forceHls) || this.isHlsUrl(streamUrl);

        if (!isHls) {
            // Native playback for non-HLS streams (MP3, AAC, OGG, MP4, WebM)
            console.log('[HLS Manager] Using native playback for:', streamUrl);
            // Cleanup any previous HLS instance before native playback
            this.detach(elementId);
            element.src = streamUrl;
            return { type: 'native', backend: 'native', url: streamUrl };
        }

        const preferNative = Boolean(options && options.preferNative);
        if (preferNative && this.canPlayNativeHls(element)) {
            return this.attachNativeFallback(elementId, streamUrl);
        }

        // Prefer hls.js (MSE) whenever supported — modern Chromium/Chrome and Android WebView
        // advertise canPlayType('application/vnd.apple.mpegurl') === 'maybe' for BuiltInHlsPlayer,
        // which sends HTTP 206 Range requests that break on many live servers and disables quality
        // levels, live-edge telemetry, and error recovery. Fast-path to native HLS only when the
        // browser has no MSE/ManagedMediaSource (e.g., legacy iOS Safari).
        if (!this.hasMseSupport() && this.canPlayNativeHls(element)) {
            return this.attachNativeFallback(elementId, streamUrl);
        }

        // Generate unique attach token to prevent race conditions
        const attachId = Symbol();
        this.activeAttachMap.set(elementId, attachId);

        // Return a Promise that will be settled via settlePendingAttach
        return new Promise((resolve, reject) => {
            // Check if there's an existing pending resolve for this elementId
            const existing = this.pendingResolves.get(elementId);
            if (existing && existing.attachId !== attachId) {
                // Cancel the old pending promise by resolving it as cancelled
                existing.resolve({ type: 'cancelled', url: existing.streamUrl });
                this.pendingResolves.delete(elementId);
            }

            // Store the resolve/reject with attachId (it will be called by settlePendingAttach)
            this.pendingResolves.set(elementId, { attachId, resolve, reject, streamUrl });

            // Start async work only after the real resolver is registered
            this._doAttach(elementId, streamUrl, attachId, options).catch((e) => {
                console.error('[HLS Manager] Attach failed:', e);
                // Ensure promise is settled even on unexpected errors
                if (this.activeAttachMap.get(elementId) === attachId) {
                    this.settlePendingAttach(elementId, {
                        type: 'error',
                        url: streamUrl,
                        error: e.message || 'Unknown error'
                    }, attachId);
                }
            });
        });
    },

    /**
     * Internal async method to perform the actual attach work
     * Separated from Promise executor to properly handle exceptions
     */
    async _doAttach(elementId, streamUrl, attachId, options = {}) {
        const element = document.getElementById(elementId);
        if (!element || !(element instanceof HTMLMediaElement)) {
            this.activeAttachMap.delete(elementId);
            this.settlePendingAttach(elementId, {
                type: 'error',
                url: streamUrl,
                error: 'Media element not found'
            }, attachId);
            return;
        }

        // Prefer hls.js whenever MSE is available; fall back to native HLS if CDN load fails
        // or Hls.isSupported() returns false.
        try {
            await this.loadHls();
        } catch (e) {
            if (this.activeAttachMap.get(elementId) !== attachId) {
                this.cleanupInstance(elementId, attachId);
                this.settlePendingAttach(elementId, { type: 'cancelled', url: streamUrl }, attachId);
                return;
            }
            this.cleanupInstance(elementId, attachId);
            this.activeAttachMap.delete(elementId);
            if (this.canPlayNativeHls(element)) {
                console.warn('[HLS Manager] hls.js load failed, falling back to native HLS:', e);
                element.src = streamUrl;
                this.settlePendingAttach(elementId, {
                    type: 'native-hls',
                    backend: 'native-hls',
                    url: streamUrl
                }, attachId);
                return;
            }
            console.error('[HLS Manager] Failed to load HLS:', e);
            this.settlePendingAttach(elementId, {
                type: 'error',
                url: streamUrl,
                error: 'Failed to load hls.js'
            }, attachId);
            return;
        }

        // Check if this attach is still valid after await
        if (this.activeAttachMap.get(elementId) !== attachId) {
            this.cleanupInstance(elementId, attachId);
            this.settlePendingAttach(elementId, { type: 'cancelled', url: streamUrl }, attachId);
            return;
        }

        if (!Hls.isSupported()) {
            this.cleanupInstance(elementId, attachId);
            this.activeAttachMap.delete(elementId);
            if (this.canPlayNativeHls(element)) {
                console.log('[HLS Manager] Hls.isSupported() is false, using native HLS');
                element.src = streamUrl;
                this.settlePendingAttach(elementId, {
                    type: 'native-hls',
                    backend: 'native-hls',
                    url: streamUrl
                }, attachId);
                return;
            }
            this.settlePendingAttach(elementId, {
                type: 'error',
                url: streamUrl,
                error: 'HLS not supported in this browser'
            }, attachId);
            return;
        }

        // Cleanup any previous instance before creating new one (use internal cleanup to not settle promise)
        this.cleanupInstance(elementId);

        // Re-register attach token after cleanup to maintain valid attach state
        this.activeAttachMap.set(elementId, attachId);

        const isLiveVideo = options && options.mode === 'live-video';
        const isRadio = options && options.mode === 'radio';
        const isShortVod = options && options.mode === 'short-vod';
        const isVod = options && options.mode === 'vod';
        const hlsBaseConfig = isLiveVideo
            ? {
                enableWorker: true,
                lowLatencyMode: true,
                backBufferLength: 30,
                maxBufferLength: 30,
                maxMaxBufferLength: 60,
                manifestLoadingMaxRetry: 4,
                manifestLoadingRetryDelay: 1000,
                levelLoadingMaxRetry: 4,
                levelLoadingRetryDelay: 1000,
                fragLoadingMaxRetry: 4,
                fragLoadingRetryDelay: 1000,
                liveSyncDurationCount: 3,
                liveMaxLatencyDurationCount: 8,
            }
            : isShortVod
                ? {
                    enableWorker: true,
                    lowLatencyMode: false,
                    backBufferLength: 10,
                    maxBufferLength: 15,
                    maxMaxBufferLength: 30,
                    manifestLoadingMaxRetry: 2,
                    manifestLoadingRetryDelay: 700,
                    levelLoadingMaxRetry: 2,
                    levelLoadingRetryDelay: 700,
                    fragLoadingMaxRetry: 2,
                    fragLoadingRetryDelay: 700,
                }
                : isVod
                    ? {
                        enableWorker: true,
                        lowLatencyMode: false,
                        backBufferLength: 30,
                        maxBufferLength: 45,
                        maxMaxBufferLength: 90,
                        manifestLoadingMaxRetry: 2,
                        manifestLoadingRetryDelay: 1000,
                        levelLoadingMaxRetry: 2,
                        levelLoadingRetryDelay: 1000,
                        fragLoadingMaxRetry: 2,
                        fragLoadingRetryDelay: 1000,
                    }
                    : {
                        enableWorker: true,
                        lowLatencyMode: false,
                        backBufferLength: 30,
                        maxBufferLength: 60,
                        maxMaxBufferLength: 120,
                        // Bounded retries so offline HLS radio streams fail over quickly
                        // into the player's fallback stream list instead of hanging.
                        manifestLoadingMaxRetry: 1,
                        levelLoadingMaxRetry: 1,
                        fragLoadingMaxRetry: 1,
                        // Radio stream optimizations
                        liveSyncDurationCount: 3,
                        liveMaxLatencyDurationCount: 10,
                    };
        if (options && typeof options.authHeader === 'string' && options.authHeader.length > 0) {
            const authVal = options.authHeader;
            const allowOnionHttp = Boolean(options.allowOnionHttp);
            const isAllowedAuthTransport = (parsedUrl) => {
                if (!parsedUrl || parsedUrl.username || parsedUrl.password) return false;
                if (parsedUrl.protocol === 'https:') {
                    const host = (parsedUrl.hostname || '').replace(/\.$/, '').toLowerCase();
                    if (host.endsWith('.onion') && !allowOnionHttp) return false;
                    return true;
                }
                if (parsedUrl.protocol === 'http:' && allowOnionHttp) {
                    const host = (parsedUrl.hostname || '').replace(/\.$/, '').toLowerCase();
                    return host.length > 6 && host.endsWith('.onion');
                }
                return false;
            };
            let streamOrigin = null;
            try {
                const originSource =
                    typeof options.authOrigin === 'string' && options.authOrigin.length > 0
                        ? options.authOrigin
                        : streamUrl;
                const parsedStream = new URL(originSource, window.location.href);
                if (isAllowedAuthTransport(parsedStream)) {
                    streamOrigin = parsedStream.origin;
                }
            } catch {
                streamOrigin = null;
            }
            if (streamOrigin) {
                hlsBaseConfig.xhrSetup = (xhr, url) => {
                    try {
                        const parsed = new URL(url, streamUrl);
                        if (parsed.origin === streamOrigin && isAllowedAuthTransport(parsed)) {
                            xhr.setRequestHeader('Authorization', authVal);
                        }
                    } catch {
                        // Never attach Authorization to malformed or cross-origin URLs.
                    }
                };
            }
        }
        const hls = new Hls(hlsBaseConfig);
        let recoveryAttempts = 0;
        let manifestReady = false;
        let consecutiveFragsLoaded = 0;
        let lastMediaRecoverAt = 0;
        let swappedAudioCodec = false;

        // Track instance immediately to prevent orphaned workers on timeout
        this.instances.set(elementId, hls);

        // Check if this attach is still valid before setting up
        if (this.activeAttachMap.get(elementId) !== attachId) {
            hls.destroy();
            if (this.instances.get(elementId) === hls) {
                this.instances.delete(elementId);
            }
            this.settlePendingAttach(elementId, { type: 'cancelled', url: streamUrl }, attachId);
            return;
        }

        // Capture the current attachId for timeout validation
        const capturedAttachId = attachId;
        const timeout = setTimeout(() => {
            // Verify this timeout belongs to the current attach
            if (this.activeAttachMap.get(elementId) !== capturedAttachId) {
                return;
            }
            this.pendingTimeouts.delete(elementId);
            this.instances.delete(elementId);
            this.activeAttachMap.delete(elementId);
            hls.destroy();
            this.settlePendingAttach(elementId, {
                type: 'error',
                url: streamUrl,
                error: 'HLS stream timeout - stream may be offline'
            }, capturedAttachId);
        }, 15000);
        this.pendingTimeouts.set(elementId, timeout);

        hls.attachMedia(element);

        hls.on(Hls.Events.MEDIA_ATTACHED, () => {
            // Check if this attach is still valid
            if (this.activeAttachMap.get(elementId) !== attachId) {
                clearTimeout(timeout);
                hls.destroy();
                return;
            }
            console.log('[HLS Manager] Media attached, loading source:', streamUrl);
            hls.loadSource(streamUrl);
        });

        hls.on(Hls.Events.MANIFEST_PARSED, (event, data) => {
            // Check if this attach is still valid
            if (this.activeAttachMap.get(elementId) !== attachId) {
                clearTimeout(timeout);
                if (this.instances.get(elementId) === hls) {
                    this.instances.delete(elementId);
                }
                hls.destroy();
                return;
            }
            clearTimeout(timeout);
            this.pendingTimeouts.delete(elementId);
            manifestReady = true;
            recoveryAttempts = 0;
            consecutiveFragsLoaded = 0;
            swappedAudioCodec = false;
            console.log('[HLS Manager] Manifest parsed, levels:', data.levels.length);
            // Instance already tracked above; no need to set again
            this.settlePendingAttach(elementId, {
                type: 'success',
                backend: 'hls.js',
                levels: data.levels.length,
                url: streamUrl
            }, attachId);
        });

        // Reset live recovery budget after sustained healthy segment loading so transient
        // blips hours apart never exhaust recoveries and permanently kill a live stream.
        const onHealthySegment = () => {
            if (this.activeAttachMap.get(elementId) !== attachId) {
                return;
            }
            consecutiveFragsLoaded += 1;
            if (recoveryAttempts > 0 && (consecutiveFragsLoaded >= 2 || element.readyState >= 3)) {
                recoveryAttempts = 0;
                swappedAudioCodec = false;
            }
        };
        hls.on(Hls.Events.FRAG_LOADED, onHealthySegment);
        hls.on(Hls.Events.FRAG_BUFFERED, onHealthySegment);

        hls.on(Hls.Events.ERROR, (event, data) => {
            // Validate this error belongs to the current attach
            if (this.activeAttachMap.get(elementId) !== attachId) {
                return;
            }
            if (data.fatal) {
                // Non-CORS HLS manifest fallback: if initial manifest XHR returned status 0
                // (typical CORS rejection) and the browser supports native HLS, transparently
                // fall back to native <video src> playback.
                const isCorsManifestFail =
                    !manifestReady &&
                    data.type === Hls.ErrorTypes.NETWORK_ERROR &&
                    data.details === Hls.ErrorDetails.MANIFEST_LOAD_ERROR &&
                    (!data.response || !data.response.code);
                if (isCorsManifestFail && this.canPlayNativeHls(element)) {
                    clearTimeout(timeout);
                    this.pendingTimeouts.delete(elementId);
                    this.clearRecoveryTimer(elementId);
                    console.warn('[HLS Manager] Manifest CORS/network error (status 0), falling back to native HLS');
                    hls.destroy();
                    this.instances.delete(elementId);
                    this.activeAttachMap.delete(elementId);
                    element.src = streamUrl;
                    this.settlePendingAttach(elementId, {
                        type: 'native-hls',
                        backend: 'native-hls',
                        url: streamUrl
                    }, attachId);
                    return;
                }

                // For live video and live radio streams already playing, attempt bounded
                // backoff recovery (including master-manifest reload for expired ?vt= tokens
                // and audio codec swap on repeated media errors) before failing over.
                const maxRecoveries = isLiveVideo ? 5 : (isRadio ? 3 : 0);
                if (maxRecoveries > 0 && manifestReady && recoveryAttempts < maxRecoveries) {
                    recoveryAttempts += 1;
                    consecutiveFragsLoaded = 0;

                    if (data.type === Hls.ErrorTypes.NETWORK_ERROR) {
                        const delayMs = Math.min(8000, 1000 * Math.pow(2, recoveryAttempts - 1));
                        const httpCode = data.response && data.response.code ? data.response.code : 0;
                        const needsManifestReload =
                            recoveryAttempts >= 2 ||
                            data.details === Hls.ErrorDetails.MANIFEST_LOAD_ERROR ||
                            data.details === Hls.ErrorDetails.LEVEL_LOAD_ERROR ||
                            data.details === Hls.ErrorDetails.AUDIO_TRACK_LOAD_ERROR ||
                            httpCode === 401 ||
                            httpCode === 403 ||
                            httpCode === 404 ||
                            httpCode === 410;
                        console.warn(
                            '[HLS Manager] Live network error (' + data.details + '), recovering in ' +
                            delayMs + 'ms (attempt ' + recoveryAttempts + '/' + maxRecoveries +
                            (needsManifestReload ? ', reloading manifest' : '') + ')'
                        );
                        this.clearRecoveryTimer(elementId);
                        const timerId = setTimeout(() => {
                            this.recoveryTimers.delete(elementId);
                            if (this.activeAttachMap.get(elementId) !== attachId) {
                                return;
                            }
                            if (this.instances.get(elementId) !== hls) {
                                return;
                            }
                            try {
                                if (needsManifestReload) {
                                    hls.loadSource(streamUrl);
                                }
                                hls.startLoad();
                            } catch (err) {
                                console.warn('[HLS Manager] Recovery startLoad failed:', err);
                            }
                        }, delayMs);
                        this.recoveryTimers.set(elementId, timerId);
                        return;
                    }

                    if (data.type === Hls.ErrorTypes.MEDIA_ERROR) {
                        const now = Date.now();
                        const waitMs = Math.max(0, 2000 - (now - lastMediaRecoverAt));
                        const doSwap = recoveryAttempts >= 2 && !swappedAudioCodec;
                        console.warn(
                            '[HLS Manager] Live media error (' + data.details + '), recovering in ' +
                            waitMs + 'ms (attempt ' + recoveryAttempts + '/' + maxRecoveries +
                            (doSwap ? ', swapping audio codec' : '') + ')'
                        );
                        this.clearRecoveryTimer(elementId);
                        const runRecover = () => {
                            this.recoveryTimers.delete(elementId);
                            if (this.activeAttachMap.get(elementId) !== attachId) {
                                return;
                            }
                            if (this.instances.get(elementId) !== hls) {
                                return;
                            }
                            lastMediaRecoverAt = Date.now();
                            try {
                                if (doSwap) {
                                    swappedAudioCodec = true;
                                    hls.swapAudioCodec();
                                }
                                hls.recoverMediaError();
                            } catch (err) {
                                console.warn('[HLS Manager] recoverMediaError failed:', err);
                            }
                        };
                        if (waitMs > 0) {
                            const timerId = setTimeout(runRecover, waitMs);
                            this.recoveryTimers.set(elementId, timerId);
                        } else {
                            runRecover();
                        }
                        return;
                    }
                }

                clearTimeout(timeout);
                this.pendingTimeouts.delete(elementId);
                this.clearRecoveryTimer(elementId);
                console.error('[HLS Manager] Fatal error:', data.type, data.details);
                hls.destroy();
                this.instances.delete(elementId);
                this.activeAttachMap.delete(elementId);
                if (this.nowPlayingElementId === elementId) {
                    this.nowPlaying = null;
                    this.nowPlayingElementId = null;
                }
                this._errorSeq = (this._errorSeq || 0) + 1;
                this.lastError = {
                    elementId: elementId,
                    error: data.details,
                    type: data.type,
                    seq: this._errorSeq
                };

                // Dispatch error event for Rust to catch
                window.dispatchEvent(new CustomEvent('hls-stream-error', {
                    detail: {
                        elementId: elementId,
                        error: data.details,
                        type: data.type
                    }
                }));

                this.settlePendingAttach(elementId, {
                    type: 'error',
                    url: streamUrl,
                    error: 'HLS error: ' + data.details
                }, attachId);
            } else {
                // Non-fatal error - hls.js will try to recover
                console.warn('[HLS Manager] Non-fatal error:', data.details);
            }
        });

        // Listen for ID3 timed metadata (now-playing info in some HLS streams)
        hls.on(Hls.Events.FRAG_PARSING_METADATA, (event, data) => {
            // Guard against stale metadata from older Hls instances
            if (this.activeAttachMap.get(elementId) !== attachId) {
                return;
            }
            const samples = data.samples || [];
            samples.forEach(sample => {
                try {
                    const frames = this.parseId3(sample.data);
                    if (frames && (frames.TIT2 || frames.TPE1)) {
                        // Store in hlsManager for polling from Rust
                        this.nowPlayingElementId = elementId;
                        this.nowPlaying = {
                            title: frames.TIT2 || null,
                            artist: frames.TPE1 || null
                        };
                        console.log('[HLS Manager] Now playing:', this.nowPlaying);

                        // Also dispatch event for any JS listeners
                        window.dispatchEvent(new CustomEvent('hls-metadata', {
                            detail: {
                                elementId: elementId,
                                title: frames.TIT2,
                                artist: frames.TPE1
                            }
                        }));
                    }
                } catch (e) {
                    // ID3 parsing errors are non-fatal
                    console.debug('[HLS Manager] ID3 parsing error:', e);
                }
            });
        });
    },

    /**
     * Internal cleanup method that removes resources without settling promises
     * Used during attach flow to avoid prematurely settling the public attach Promise
     */
    cleanupInstance(elementId, expectedAttachId = null) {
        // Clear timeouts but DON'T settle pending promises
        const pendingTimeout = this.pendingTimeouts.get(elementId);
        if (pendingTimeout) {
            clearTimeout(pendingTimeout);
            this.pendingTimeouts.delete(elementId);
        }
        this.clearRecoveryTimer(elementId);

        // Clear active attach token
        if (expectedAttachId === null || this.activeAttachMap.get(elementId) === expectedAttachId) {
            this.activeAttachMap.delete(elementId);
        }

        // Destroy HLS instance if exists
        const hls = this.instances.get(elementId);
        if (hls) {
            console.log('[HLS Manager] Destroying HLS instance for:', elementId);
            hls.destroy();
            this.instances.delete(elementId);
        }

        // Clear now playing metadata only if this audio owned it
        if (this.nowPlayingElementId === elementId) {
            this.nowPlaying = null;
            this.nowPlayingElementId = null;
        }
    },

    /**
     * Detach and cleanup HLS instance (public API - settles pending promises)
     */
    detach(elementId) {
        const pending = this.pendingResolves.get(elementId);
        const pendingAttachId = pending ? pending.attachId : null;

        this.clearPendingAttach(elementId, false);

        // Clear active attach token to invalidate pending operations
        this.activeAttachMap.delete(elementId);

        // Resolve any in-flight attach Promise as cancelled
        if (pendingAttachId) {
            this.settlePendingAttach(elementId, { type: 'cancelled', url: pending ? pending.streamUrl : undefined }, pendingAttachId);
        } else {
            // No pending attach, clean up the entry
            this.pendingResolves.delete(elementId);
        }

        const hls = this.instances.get(elementId);
        if (hls) {
            console.log('[HLS Manager] Destroying HLS instance for:', elementId);
            hls.destroy();
            this.instances.delete(elementId);
        }
        // Clear now playing metadata only if this audio owned it
        if (this.nowPlayingElementId === elementId) {
            this.nowPlaying = null;
            this.nowPlayingElementId = null;
        }
    },

    /**
     * Get available quality levels for HLS stream
     */
    getQualityLevels(elementId) {
        const hls = this.instances.get(elementId);
        if (!hls || !hls.levels) return [];

        return hls.levels.map((level, i) => ({
            index: i,
            bitrate: level.bitrate || 0,
            height: level.height || 0,
            name: level.height
                ? `${level.height}p`
                : (level.name || (level.bitrate ? `${Math.round(level.bitrate / 1000)}kbps` : `Level ${i + 1}`))
        }));
    },

    /**
     * Set quality level for HLS stream (-1 for auto)
     */
    setQualityLevel(elementId, levelIndex) {
        const hls = this.instances.get(elementId);
        if (hls) {
            hls.currentLevel = levelIndex;
        }
    },

    /**
     * Seek to live edge for an active HLS live stream.
     */
    jumpToLive(elementId) {
        const video = document.getElementById(elementId);
        const hls = this.instances.get(elementId);
        if (!video) return false;
        if (hls && typeof hls.liveSyncPosition === 'number' && !Number.isNaN(hls.liveSyncPosition)) {
            video.currentTime = hls.liveSyncPosition;
            video.play().catch(() => {});
            return true;
        }
        if (video.seekable && video.seekable.length > 0) {
            video.currentTime = video.seekable.end(video.seekable.length - 1);
            video.play().catch(() => {});
            return true;
        }
        return false;
    },

    /**
     * Return live-edge lag in seconds (0 if at edge or non-live).
     */
    getLiveLagSeconds(elementId) {
        const video = document.getElementById(elementId);
        const hls = this.instances.get(elementId);
        if (!video) return 0;
        if (hls && typeof hls.liveSyncPosition === 'number' && !Number.isNaN(hls.liveSyncPosition)) {
            return Math.max(0, Math.round(hls.liveSyncPosition - video.currentTime));
        }
        if (video.seekable && video.seekable.length > 0) {
            const end = video.seekable.end(video.seekable.length - 1);
            return Math.max(0, Math.round(end - video.currentTime));
        }
        return 0;
    },

    /**
     * Toggle browser native Picture-in-Picture on a video element when supported.
     */
    async togglePiP(elementId) {
        const video = document.getElementById(elementId);
        if (!video || !document.pictureInPictureEnabled) return false;
        try {
            if (document.pictureInPictureElement === video) {
                await document.exitPictureInPicture();
            } else {
                await video.requestPictureInPicture();
            }
            return true;
        } catch (_e) {
            return false;
        }
    },

    /**
     * Toggle fullscreen on container (falling back to the video element / WebKit API).
     */
    async toggleFullscreen(containerId, videoId) {
        const target = (containerId && document.getElementById(containerId)) || document.getElementById(videoId);
        const video = videoId ? document.getElementById(videoId) : target;
        if (!target && !video) return false;
        try {
            if (document.fullscreenElement) {
                await document.exitFullscreen();
                return true;
            }
            if (target && target.requestFullscreen) {
                await target.requestFullscreen();
                return true;
            }
            if (video && typeof video.webkitEnterFullscreen === 'function') {
                video.webkitEnterFullscreen();
                return true;
            }
            return false;
        } catch (_e) {
            return false;
        }
    },

    /**
     * Set playback speed safely on a media element.
     */
    setPlaybackRate(elementId, rate) {
        const el = document.getElementById(elementId);
        if (!el || typeof rate !== 'number' || !Number.isFinite(rate) || rate <= 0) return false;
        try {
            el.playbackRate = rate;
            return true;
        } catch (_e) {
            return false;
        }
    },

    /**
     * Seek a media element to an absolute time in seconds (clamped to duration when finite).
     */
    seekTo(elementId, seconds) {
        const el = document.getElementById(elementId);
        if (!el || typeof seconds !== 'number' || !Number.isFinite(seconds)) return false;
        try {
            const max = Number.isFinite(el.duration) && el.duration > 0 ? el.duration : seconds;
            el.currentTime = Math.max(0, Math.min(seconds, max));
            return true;
        } catch (_e) {
            return false;
        }
    },

    /**
     * Toggle play/pause on a media element, retrying muted if autoplay policy blocks unmuted play.
     */
    async togglePlayPause(elementId) {
        const el = document.getElementById(elementId);
        if (!el) return 'missing';
        if (!el.paused && !el.ended) {
            try { el.pause(); } catch (_e) {}
            return 'paused';
        }
        try {
            await el.play();
            return 'playing';
        } catch (e) {
            if (e && e.name === 'NotAllowedError' && !el.muted) {
                el.muted = true;
                try {
                    await el.play();
                    return 'muted-autoplay';
                } catch (_e2) {
                    return 'blocked';
                }
            }
            return 'blocked';
        }
    },

    /**
     * Set muted state on a media element.
     */
    setMuted(elementId, muted) {
        const el = document.getElementById(elementId);
        if (!el) return false;
        el.muted = Boolean(muted);
        return true;
    },

    /**
     * Show or hide the first available text track (closed captions / subtitles).
     */
    setCaptionsEnabled(elementId, enabled) {
        const el = document.getElementById(elementId);
        if (!el || !el.textTracks) return false;
        let shown = false;
        for (let i = 0; i < el.textTracks.length; i++) {
            const track = el.textTracks[i];
            if (enabled && !shown) {
                track.mode = 'showing';
                shown = true;
            } else {
                track.mode = 'hidden';
            }
        }
        return shown;
    },

    /**
     * Read current playback metrics for scrubbers, resume persistence, and smart aspect fit.
     */
    getPlaybackSnapshot(elementId) {
        const el = document.getElementById(elementId);
        if (!el) return null;
        let bufferedEnd = 0;
        try {
            if (el.buffered && el.buffered.length > 0) {
                bufferedEnd = el.buffered.end(el.buffered.length - 1);
            }
        } catch (_e) {}
        return {
            currentTime: Number.isFinite(el.currentTime) ? el.currentTime : 0,
            duration: Number.isFinite(el.duration) ? el.duration : 0,
            paused: Boolean(el.paused),
            muted: Boolean(el.muted),
            bufferedEnd: Number.isFinite(bufferedEnd) ? bufferedEnd : 0,
            videoWidth: el.videoWidth || 0,
            videoHeight: el.videoHeight || 0,
            readyState: el.readyState || 0
        };
    },

    /**
     * Basic ID3v2 frame parsing for TIT2 (title) and TPE1 (artist)
     */
    parseId3(data) {
        if (!data || data.length < 10) return null;

        const frames = {};

        // Check for ID3 header
        const id3 = String.fromCharCode(data[0], data[1], data[2]);
        if (id3 !== 'ID3') return null;

        // Get ID3 version (byte 3 is major version: 3 for ID3v2.3, 4 for ID3v2.4)
        const majorVersion = data[3];

        let offset = 10; // Skip ID3 header

        while (offset < data.length - 10) {
            const frameId = String.fromCharCode(data[offset], data[offset + 1], data[offset + 2], data[offset + 3]);
            if (frameId === '\0\0\0\0') break;

            // ID3v2.4 uses syncsafe integers (7 bits per byte), v2.3 uses regular integers
            let size;
            if (majorVersion >= 4) {
                // Syncsafe: 7 bits per byte
                size = ((data[offset + 4] & 0x7f) << 21) |
                       ((data[offset + 5] & 0x7f) << 14) |
                       ((data[offset + 6] & 0x7f) << 7) |
                       (data[offset + 7] & 0x7f);
            } else {
                // Use unsigned byte masking to prevent sign extension for values >= 128
                size = ((data[offset + 4] & 0xff) << 24) |
                       ((data[offset + 5] & 0xff) << 16) |
                       ((data[offset + 6] & 0xff) << 8) |
                       (data[offset + 7] & 0xff);
            }
            // Ensure size is positive and fits within remaining buffer (accounting for 10-byte frame header)
            if (size <= 0 || size > data.length - offset - 10) break;

            offset += 10; // Skip frame header

            if (frameId === 'TIT2' || frameId === 'TPE1') {
                // Text encoding byte + text content
                const encoding = data[offset];
                const textData = data.slice(offset + 1, offset + size);

                let text = '';
                if (encoding === 0 || encoding === 3) {
                    // encoding 0 = ISO-8859-1, encoding 3 = UTF-8
                    const charset = encoding === 0 ? 'iso-8859-1' : 'utf-8';
                    text = new TextDecoder(charset).decode(textData);
                } else if (encoding === 1) {
                    // UTF-16 with BOM
                    text = new TextDecoder('utf-16').decode(textData);
                } else if (encoding === 2) {
                    // UTF-16BE without BOM
                    text = new TextDecoder('utf-16be').decode(textData);
                }

                if (text) {
                    frames[frameId] = text.replace(/\0/g, '').trim();
                }
            }

            offset += size;
        }

        return frames;
    }
};
