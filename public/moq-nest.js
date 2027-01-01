// NIP-53 Nests Web / Android WebView MoQ Audio Engine
// Built on pure-permissive `@moq/net` standalone (MIT OR Apache-2.0) + native WebCodecs Opus.
//
// One moq group (QUIC uni-stream) per FRAMES_PER_GROUP frames instead of one
// per frame. `@moq/net`'s `Track.writeFrame` opens + FINs a group per call, so
// per-frame writes create 50 streams/sec — past the production relay's ~40
// streams/sec per-subscriber forward ceiling. Batching to 50 frames/group =
// 1 stream/sec (late-join gap <= 1s).
const FRAMES_PER_GROUP = 50;

// Shared AudioEncoder configuration (used at publish setup and re-applied by
// `unmute` after `mute`'s `reset()` — per the WebCodecs spec `reset()` moves
// the encoder to "unconfigured").
const AUDIO_ENCODER_CONFIG = {
    codec: 'opus',
    sampleRate: 48000,
    numberOfChannels: 1,
    bitrate: 64000,
};

// Adaptive WebAudio playout jitter parameters (seconds).
const JITTER_MIN_TARGET_S = 0.06;
const JITTER_MAX_TARGET_S = 0.14;
const JITTER_DRIFT_MAX_S = 0.35;

function isPublicIpv4Parts(a, b, c, d) {
    if ([a, b, c, d].some((n) => !Number.isInteger(n) || n < 0 || n > 255)) return false;
    if (a === 0 || a === 10 || a === 127) return false;
    if (a === 100 && (b & 0xc0) === 64) return false; // CGNAT 100.64.0.0/10
    if (a === 169 && b === 254) return false; // Link-local / metadata
    if (a === 172 && b >= 16 && b <= 31) return false; // RFC 1918
    if (a === 192 && b === 0 && c === 0) return false; // IETF protocol assignments
    if (a === 192 && b === 0 && c === 2) return false; // TEST-NET-1
    if (a === 192 && b === 168) return false; // RFC 1918
    if (a === 198 && (b === 18 || b === 19)) return false; // Benchmarking
    if (a === 198 && b === 51 && c === 100) return false; // TEST-NET-2
    if (a === 203 && b === 0 && c === 113) return false; // TEST-NET-3
    if (a >= 224) return false; // Multicast & reserved / broadcast
    return true;
}

function isPublicIpv6(rawHost) {
    const ip = rawHost.replace(/^\[|\]$/g, '').toLowerCase();
    if (!ip || ip === '::' || ip === '::1') return false;
    // IPv4-mapped IPv6 dotted form: ::ffff:a.b.c.d
    const v4MappedDotted = ip.match(/^::ffff:(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (v4MappedDotted) {
        return isPublicIpv4Parts(
            Number(v4MappedDotted[1]),
            Number(v4MappedDotted[2]),
            Number(v4MappedDotted[3]),
            Number(v4MappedDotted[4]),
        );
    }
    // IPv4-mapped IPv6 normalized hex form (what browser URL parser emits): ::ffff:hhhh:hhhh
    const v4MappedHex = ip.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/);
    if (v4MappedHex) {
        const hi = parseInt(v4MappedHex[1], 16);
        const lo = parseInt(v4MappedHex[2], 16);
        return isPublicIpv4Parts((hi >> 8) & 0xff, hi & 0xff, (lo >> 8) & 0xff, lo & 0xff);
    }
    // Expand first hextet(s) for prefix classification.
    const parts = ip.split('::');
    if (parts.length > 2) return false;
    const head = parts[0] ? parts[0].split(':').filter(Boolean) : [];
    const tail = parts.length === 2 && parts[1] ? parts[1].split(':').filter(Boolean) : [];
    const missing = 8 - (head.length + tail.length);
    if (parts.length === 1 && head.length !== 8) return false;
    if (parts.length === 2 && missing < 0) return false;
    const full = head
        .concat(Array(Math.max(0, missing)).fill('0'))
        .concat(tail)
        .map((h) => parseInt(h, 16));
    if (full.length !== 8 || full.some((n) => !Number.isInteger(n) || n < 0 || n > 0xffff)) {
        return false;
    }
    // Unspecified, loopback, IPv4-compatible (::a.b.c.d)
    if (full.slice(0, 6).every((n) => n === 0)) return false;
    // NAT64 well-known prefix 64:ff9b::/96
    if (full[0] === 0x0064 && full[1] === 0xff9b && full.slice(2, 6).every((n) => n === 0)) {
        return isPublicIpv4Parts(
            (full[6] >> 8) & 0xff,
            full[6] & 0xff,
            (full[7] >> 8) & 0xff,
            full[7] & 0xff,
        );
    }
    const first = full[0];
    if ((first & 0xfe00) === 0xfc00) return false; // ULA fc00::/7
    if ((first & 0xffc0) === 0xfe80) return false; // Link-local fe80::/10
    if ((first & 0xffc0) === 0xfec0) return false; // Site-local fec0::/10
    if ((first & 0xff00) === 0xff00) return false; // Multicast ff00::/8
    if (first === 0x2001 && full[1] === 0x0db8) return false; // Documentation 2001:db8::/32
    return true;
}

function isSafePublicHttpsUrl(raw) {
    if (typeof raw !== 'string' || !raw.trim()) return false;
    let url;
    try {
        url = new URL(raw.trim());
    } catch (_) {
        return false;
    }
    if (url.protocol !== 'https:') return false;
    if (url.username || url.password) return false;
    const host = (url.hostname || '').replace(/\.$/, '').toLowerCase();
    if (!host) return false;
    if (host.startsWith('[') || host.includes(':')) {
        return isPublicIpv6(host);
    }
    const v4Match = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
    if (v4Match) {
        return isPublicIpv4Parts(
            Number(v4Match[1]),
            Number(v4Match[2]),
            Number(v4Match[3]),
            Number(v4Match[4]),
        );
    }
    if (
        host === 'localhost' ||
        host.endsWith('.localhost') ||
        host.endsWith('.local') ||
        host.endsWith('.internal') ||
        host.endsWith('.lan') ||
        host.endsWith('.home.arpa') ||
        host.endsWith('.localdomain')
    ) {
        return false;
    }
    // Reject single-label intranet hostnames.
    return host.includes('.');
}

function sanitizeTimestampUs(rawTs, lastTs) {
    let ts;
    if (typeof rawTs === 'number' && Number.isFinite(rawTs)) {
        ts = Math.trunc(rawTs);
    } else if (typeof rawTs === 'bigint') {
        ts = Number(rawTs);
    } else {
        ts = lastTs >= 0 ? lastTs + 20_000 : 0;
    }
    if (!Number.isFinite(ts) || ts < 0) ts = 0;
    if (lastTs >= 0 && ts < lastTs) ts = lastTs;
    if (ts > Number.MAX_SAFE_INTEGER) ts = Number.MAX_SAFE_INTEGER;
    return ts;
}

// Inline AudioWorklet processor source for Firefox 130+ (which ships WebCodecs
// AudioEncoder + AudioData without Chromium's MediaStreamTrackProcessor).
const CAPTURE_WORKLET_SOURCE = `
class NestPcmCaptureProcessor extends AudioWorkletProcessor {
    constructor() {
        super();
        this._buf = new Float32Array(960);
        this._offset = 0;
    }
    process(inputs) {
        const input = inputs[0];
        if (!input || input.length === 0) return true;
        const ch0 = input[0];
        if (!ch0 || ch0.length === 0) return true;
        const numCh = input.length;
        for (let i = 0; i < ch0.length; i++) {
            let s = ch0[i];
            if (numCh > 1) {
                for (let c = 1; c < numCh; c++) {
                    s += input[c][i] || 0;
                }
                s /= numCh;
            }
            this._buf[this._offset++] = s;
            if (this._offset >= this._buf.length) {
                const frame = this._buf;
                this._buf = new Float32Array(960);
                this._offset = 0;
                this.port.postMessage(frame, [frame.buffer]);
            }
        }
        return true;
    }
}
registerProcessor('nest-pcm-capture', NestPcmCaptureProcessor);
`;

function writeBatchedFrame(conn, track, frame) {
    let state = conn.publisherGroupState.get(track);
    if (!state) {
        state = { group: track.appendGroup(), count: 0 };
        conn.publisherGroupState.set(track, state);
    }
    state.group.writeFrame(frame);
    state.count += 1;
    if (state.count >= FRAMES_PER_GROUP) {
        try { state.group.close(); } catch (_) {}
        conn.publisherGroupState.delete(track);
    }
}

// FIN any open batch groups (mute edge, track close, disconnect) so listeners
// see a clean group boundary instead of a half-delivered group.
function closeOpenGroups(conn) {
    for (const state of conn.publisherGroupState.values()) {
        try { state.group.close(); } catch (_) {}
    }
    conn.publisherGroupState.clear();
}

// EGG-12 informative broadcast catalog describing our Opus audio track.
function buildEgg12CatalogBytes() {
    const catalog = {
        audio: {
            renditions: {
                'audio/data': {
                    codec: 'opus',
                    sampleRate: AUDIO_ENCODER_CONFIG.sampleRate,
                    numberOfChannels: AUDIO_ENCODER_CONFIG.numberOfChannels,
                    bitrate: AUDIO_ENCODER_CONFIG.bitrate,
                    container: { kind: 'legacy' },
                },
            },
        },
    };
    return new TextEncoder().encode(JSON.stringify(catalog));
}

function stopCapturePipeline(conn) {
    conn.captureActive = false;
    if (conn.captureReader) {
        try { conn.captureReader.cancel(); } catch (_) {}
        conn.captureReader = null;
    }
    if (conn.captureWorkletNode) {
        try { conn.captureWorkletNode.port.onmessage = null; } catch (_) {}
        try { conn.captureWorkletNode.disconnect(); } catch (_) {}
        conn.captureWorkletNode = null;
    }
    if (conn.captureScriptNode) {
        try { conn.captureScriptNode.onaudioprocess = null; } catch (_) {}
        try { conn.captureScriptNode.disconnect(); } catch (_) {}
        conn.captureScriptNode = null;
    }
    if (conn.captureSourceNode) {
        try { conn.captureSourceNode.disconnect(); } catch (_) {}
        conn.captureSourceNode = null;
    }
    if (conn.captureSilentGain) {
        try { conn.captureSilentGain.disconnect(); } catch (_) {}
        conn.captureSilentGain = null;
    }
    if (conn.captureAudioContext) {
        try { conn.captureAudioContext.close(); } catch (_) {}
        conn.captureAudioContext = null;
    }
    if (conn.mediaStream) {
        conn.mediaStream.getTracks().forEach(t => {
            try { t.stop(); } catch (_) {}
        });
        conn.mediaStream = null;
    }
}

window.nestAudioManager = window.nestAudioManager || {
    connections: new Map(),
    _moqModule: null,
    _moqLoading: null,
    _sharedAudioContext: null,
    _workletBlobUrl: null,
    _workletRegistered: false,

    async _releaseSharedResources() {
        const ctx = this._sharedAudioContext;
        this._sharedAudioContext = null;
        this._workletRegistered = false;
        if (this._workletBlobUrl) {
            try { URL.revokeObjectURL(this._workletBlobUrl); } catch (_) {}
            this._workletBlobUrl = null;
        }
        if (ctx && ctx.state !== 'closed') {
            try { await ctx.close(); } catch (_) {}
        }
    },

    _getAudioContext() {
        if (!this._sharedAudioContext || this._sharedAudioContext.state === 'closed') {
            this._sharedAudioContext = new AudioContext({ sampleRate: 48000 });
        }
        if (this._sharedAudioContext.state === 'suspended') {
            this._sharedAudioContext.resume().catch(() => {});
        }
        return this._sharedAudioContext;
    },

    _ensureMasterGain(conn) {
        const audioContext = this._getAudioContext();
        if (!conn.masterGainNode || conn.masterGainContext !== audioContext) {
            if (conn.masterGainNode) {
                try { conn.masterGainNode.disconnect(); } catch (_) {}
            }
            const master = audioContext.createGain();
            master.gain.value = conn.isDeafened ? 0.0 : conn.masterVolume;
            master.connect(audioContext.destination);
            conn.masterGainNode = master;
            conn.masterGainContext = audioContext;
        }
        return conn.masterGainNode;
    },

    async _loadMoq() {
        if (this._moqModule) return this._moqModule;
        if (this._moqLoading) return this._moqLoading;
        const pending = (async () => {
            try {
                // Vendored `@moq/net` (public/vendor/moq-net.esm.js, built by
                // `npm run moq:build`) rather than a CDN import, so the page
                // loads scripts from this origin only. Root-absolute path works
                // on both Web and Android WebView (no `<base href="/">`) from
                // nested routes like `/nests/<naddr>`.
                const mod = await import('/vendor/moq-net.esm.js');
                this._moqModule = mod;
                return mod;
            } finally {
                if (this._moqLoading === pending) {
                    this._moqLoading = null;
                }
            }
        })();
        this._moqLoading = pending;
        return pending;
    },

    _getConnection(publisherId) {
        return this.connections.get(publisherId);
    },

    async init(publisherId) {
        let conn = this.connections.get(publisherId);
        if (conn && this._moqModule && !conn.disconnected) {
            return { type: 'success' };
        }
        if (!conn || conn.disconnected) {
            conn = {
                state: 'disconnected',
                disconnected: false,
                captureGen: 0,
                lastEncodedTimestampUs: -1,
                connection: null,
                myPubkeyHex: null,
                publisherBroadcast: null,
                publisherTracks: new Set(),
                publisherGroupState: new Map(),
                subscribers: new Map(),
                speakerVolumes: new Map(),
                masterVolume: 1.0,
                isDeafened: false,
                masterGainNode: null,
                masterGainContext: null,
                selectedDeviceId: null,
                audioEncoder: null,
                mediaStream: null,
                captureActive: false,
                captureReader: null,
                captureAudioContext: null,
                captureSourceNode: null,
                captureWorkletNode: null,
                captureScriptNode: null,
                captureSilentGain: null,
                // A publisher starts muted: nothing from the microphone is encoded
                // or sent until the user unmutes.
                micMuted: true,
                micLevel: 0.0,
                error: null,
                participantTracks: [],
                announcedParticipants: [],
                announceTask: null,
            };
            this.connections.set(publisherId, conn);
        }
        try {
            await this._loadMoq();
            if (conn.disconnected || this.connections.get(publisherId) !== conn) {
                return { type: 'error', error: 'Disconnected during initialization' };
            }
            return { type: 'success' };
        } catch (e) {
            if (this.connections.get(publisherId) === conn && !conn.connection) {
                this.connections.delete(publisherId);
            }
            return { type: 'error', error: 'Failed to load MoQ library: ' + (e.message || e) };
        }
    },

    async connect(publisherId, authUrl, relayUrl, namespace, jwt, myPubkeyHex) {
        const conn = this._getConnection(publisherId);
        if (!conn || conn.disconnected) return { type: 'error', error: 'Not initialized' };
        if (!isSafePublicHttpsUrl(relayUrl)) {
            conn.state = 'error';
            conn.error = 'Nest MoQ relay URL must be a public https:// endpoint';
            return { type: 'error', error: conn.error };
        }
        if (authUrl && !isSafePublicHttpsUrl(authUrl)) {
            conn.state = 'error';
            conn.error = 'Nest auth service URL must be a public https:// endpoint';
            return { type: 'error', error: conn.error };
        }
        try {
            conn.state = 'connecting';
            const Moq = this._moqModule || (await this._loadMoq());
            if (conn.disconnected || this.connections.get(publisherId) !== conn) {
                return { type: 'error', error: 'Disconnected during connect' };
            }
            const url = new URL(relayUrl);
            url.pathname = '/' + namespace;
            // WebTransport does not support custom headers on HTTP/3 CONNECT,
            // so the short-TTL JWT is passed as a URL query parameter.
            if (jwt) url.searchParams.set('jwt', jwt);

            // QMux-over-WebSocket fallback races WebTransport vs WebSocket for
            // browsers and Android WebView versions without WebTransport.
            const wtConn = await Moq.Connection.connect(url, { websocket: {} });
            if (conn.disconnected || this.connections.get(publisherId) !== conn) {
                try { wtConn.close(); } catch (_) {}
                return { type: 'error', error: 'Disconnected during connect' };
            }
            conn.connection = wtConn;
            conn.myPubkeyHex = myPubkeyHex;
            conn.lastEncodedTimestampUs = -1;
            conn.state = 'connected';

            // EGG-03 ANNOUNCE subscription for real-time speaker discovery.
            this._startAnnounceLoop(publisherId);

            return { type: 'success' };
        } catch (e) {
            if (conn.audioEncoder) {
                try { conn.audioEncoder.close(); } catch (_) {}
                conn.audioEncoder = null;
            }
            stopCapturePipeline(conn);
            if (conn.publisherBroadcast) {
                try { conn.publisherBroadcast.close(); } catch (_) {}
                conn.publisherBroadcast = null;
            }
            closeOpenGroups(conn);
            conn.publisherTracks.clear();
            if (!conn.disconnected) {
                conn.state = 'error';
                conn.error = e.message || String(e);
            }
            return { type: 'error', error: e.message || String(e) };
        }
    },

    _startAnnounceLoop(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn || !conn.connection) return;
        if (conn.announceTask) return;

        const pubkeyRegex = /^[0-9a-f]{64}$/;
        conn.announceTask = (async () => {
            try {
                const announced = conn.connection.announced();
                for (;;) {
                    const entry = await announced.next();
                    if (!entry) break;
                    if (!pubkeyRegex.test(entry.path)) continue;
                    if (entry.path === conn.myPubkeyHex) continue;
                    if (entry.active) {
                        if (!conn.announcedParticipants.includes(entry.path)) {
                            conn.announcedParticipants.push(entry.path);
                        }
                    } else {
                        conn.announcedParticipants = conn.announcedParticipants.filter(
                            (p) => p !== entry.path,
                        );
                    }
                }
            } catch (e) {
                if (conn.state === 'connected' || conn.state === 'publishing') {
                    console.warn('[MoQ Nest] Announce loop ended:', e);
                }
            }
        })();
    },

    pollAnnouncedParticipants(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return [];
        return conn.announcedParticipants || [];
    },

    async _openMicStream(deviceId) {
        const baseConstraints = {
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
        };
        if (deviceId) {
            try {
                return await navigator.mediaDevices.getUserMedia({
                    audio: { ...baseConstraints, deviceId: { exact: deviceId } },
                });
            } catch (err) {
                console.warn('[MoQ Nest] Selected mic device unavailable, falling back to default:', err);
            }
        }
        return await navigator.mediaDevices.getUserMedia({ audio: baseConstraints });
    },

    async _startMicCapture(conn) {
        stopCapturePipeline(conn);
        if (conn.disconnected) {
            throw new Error('Disconnected before microphone capture');
        }
        const captureGen = ++conn.captureGen;
        conn.captureActive = true;
        const stream = await this._openMicStream(conn.selectedDeviceId);
        if (conn.disconnected || !conn.captureActive || conn.captureGen !== captureGen) {
            stream.getTracks().forEach((t) => {
                try { t.stop(); } catch (_) {}
            });
            throw new Error('Disconnected during microphone prompt');
        }
        conn.mediaStream = stream;

        const audioTrack = conn.mediaStream.getAudioTracks()[0];
        if (!audioTrack) {
            stopCapturePipeline(conn);
            throw new Error('No audio track returned by microphone');
        }

        // Path A: Chromium / Android WebView native MediaStreamTrackProcessor.
        if (typeof window.MediaStreamTrackProcessor === 'function') {
            const processor = new MediaStreamTrackProcessor({ track: audioTrack });
            const reader = processor.readable.getReader();
            conn.captureReader = reader;
            let planeScratch = new Float32Array(960);
            let monoScratch = new Float32Array(960);
            let lastInputTsUs = -1;

            (async () => {
                try {
                    while (conn.captureActive && !conn.disconnected && conn.captureGen === captureGen) {
                        const result = await reader.read();
                        if (result.done || !conn.captureActive || conn.disconnected || conn.captureGen !== captureGen) {
                            if (result.value) result.value.close();
                            break;
                        }
                        if (!conn.micMuted && conn.audioEncoder && conn.audioEncoder.state === 'configured') {
                            const rawData = result.value;
                            const numFrames = rawData.numberOfFrames;
                            const numChannels = Math.max(1, rawData.numberOfChannels || 1);
                            const needsSanitize =
                                typeof rawData.timestamp !== 'number' ||
                                !Number.isFinite(rawData.timestamp) ||
                                rawData.timestamp < 0 ||
                                numChannels > 1;
                            if (numFrames > planeScratch.length) {
                                planeScratch = new Float32Array(numFrames);
                            }
                            if (needsSanitize && numFrames > monoScratch.length) {
                                monoScratch = new Float32Array(numFrames);
                            }
                            let peak = 0.0;
                            let downmixedOk = false;
                            try {
                                const planeView = planeScratch.subarray(0, numFrames);
                                const monoView = needsSanitize ? monoScratch.subarray(0, numFrames) : null;
                                if (monoView) monoView.fill(0.0);
                                for (let ch = 0; ch < numChannels; ch++) {
                                    rawData.copyTo(planeView, {
                                        planeIndex: ch,
                                        format: 'f32-planar',
                                    });
                                    for (let i = 0; i < numFrames; i++) {
                                        const sample = planeView[i];
                                        const abs = Math.abs(sample);
                                        if (abs > peak) peak = abs;
                                        if (monoView) monoView[i] += sample;
                                    }
                                }
                                if (monoView && numChannels > 1) {
                                    const inv = 1.0 / numChannels;
                                    for (let i = 0; i < numFrames; i++) {
                                        monoView[i] *= inv;
                                    }
                                }
                                conn.micLevel = peak;
                                downmixedOk = !!monoView;
                            } catch (_) {}
                            try {
                                if (needsSanitize && downmixedOk && typeof window.AudioData === 'function') {
                                    const safeTs = sanitizeTimestampUs(rawData.timestamp, lastInputTsUs);
                                    lastInputTsUs = safeTs;
                                    const sanitized = new AudioData({
                                        format: 'f32-planar',
                                        sampleRate: rawData.sampleRate,
                                        numberOfFrames: numFrames,
                                        numberOfChannels: 1,
                                        timestamp: safeTs,
                                        data: monoScratch.subarray(0, numFrames),
                                    });
                                    try {
                                        conn.audioEncoder.encode(sanitized);
                                    } finally {
                                        sanitized.close();
                                    }
                                } else {
                                    lastInputTsUs = sanitizeTimestampUs(rawData.timestamp, lastInputTsUs);
                                    conn.audioEncoder.encode(rawData);
                                }
                            } catch (encErr) {
                                console.warn('[MoQ Nest] Encode error:', encErr);
                            }
                        } else if (conn.micMuted) {
                            conn.micLevel = 0.0;
                        }
                        result.value.close();
                    }
                } catch (e) {
                    if (conn.captureActive && !conn.disconnected && conn.state === 'publishing') {
                        console.error('[MoQ Nest] Audio read loop error:', e);
                    }
                }
            })();
            return;
        }

        // Path B: Pure-JS AudioWorkletNode PCM capture fallback (Firefox 130+ desktop).
        if (typeof window.AudioData !== 'function') {
            stopCapturePipeline(conn);
            throw new Error('This browser does not support WebCodecs AudioData for live speaking');
        }

        const captureCtx = new AudioContext({ sampleRate: AUDIO_ENCODER_CONFIG.sampleRate });
        if (captureCtx.state === 'suspended') {
            await captureCtx.resume().catch(() => {});
        }
        if (conn.disconnected || !conn.captureActive || conn.captureGen !== captureGen) {
            try { captureCtx.close(); } catch (_) {}
            stopCapturePipeline(conn);
            throw new Error('Disconnected during audio context setup');
        }
        conn.captureAudioContext = captureCtx;
        const source = captureCtx.createMediaStreamSource(conn.mediaStream);
        conn.captureSourceNode = source;

        const silentGain = captureCtx.createGain();
        silentGain.gain.value = 0.0;
        silentGain.connect(captureCtx.destination);
        conn.captureSilentGain = silentGain;

        let frameIndex = 0;
        const sampleRate = captureCtx.sampleRate || AUDIO_ENCODER_CONFIG.sampleRate;
        const handlePcmChunk = (pcm) => {
            if (!conn.captureActive || conn.disconnected) return;
            const timestampUs = Math.max(0, Math.round((frameIndex * pcm.length * 1_000_000) / sampleRate));
            frameIndex += 1;
            if (conn.micMuted || !conn.audioEncoder || conn.audioEncoder.state !== 'configured') {
                conn.micLevel = 0.0;
                return;
            }
            let peak = 0.0;
            for (let i = 0; i < pcm.length; i++) {
                const abs = Math.abs(pcm[i]);
                if (abs > peak) peak = abs;
            }
            conn.micLevel = peak;
            try {
                const audioData = new AudioData({
                    format: 'f32-planar',
                    sampleRate,
                    numberOfFrames: pcm.length,
                    numberOfChannels: 1,
                    timestamp: timestampUs,
                    data: pcm,
                });
                conn.audioEncoder.encode(audioData);
                audioData.close();
            } catch (e) {
                console.warn('[MoQ Nest] Worklet AudioData encode error:', e);
            }
        };

        if (captureCtx.audioWorklet) {
            try {
                if (!this._workletBlobUrl) {
                    const blob = new Blob([CAPTURE_WORKLET_SOURCE], { type: 'application/javascript' });
                    this._workletBlobUrl = URL.createObjectURL(blob);
                }
                await captureCtx.audioWorklet.addModule(this._workletBlobUrl);
                this._workletRegistered = true;
                if (conn.disconnected || !conn.captureActive || conn.captureGen !== captureGen) {
                    stopCapturePipeline(conn);
                    throw new Error('Disconnected during AudioWorklet setup');
                }
                const workletNode = new AudioWorkletNode(captureCtx, 'nest-pcm-capture', {
                    numberOfInputs: 1,
                    numberOfOutputs: 1,
                    channelCount: 1,
                });
                workletNode.port.onmessage = (ev) => {
                    if (ev.data instanceof Float32Array) {
                        handlePcmChunk(ev.data);
                    }
                };
                source.connect(workletNode);
                workletNode.connect(silentGain);
                conn.captureWorkletNode = workletNode;
                return;
            } catch (workletErr) {
                if (conn.disconnected || !conn.captureActive || conn.captureGen !== captureGen) {
                    throw workletErr;
                }
                console.warn('[MoQ Nest] AudioWorklet fallback unavailable, trying ScriptProcessor:', workletErr);
            }
        }

        // Last-resort capture fallback if CSP blocks Blob AudioWorklets.
        if (typeof captureCtx.createScriptProcessor === 'function') {
            const scriptNode = captureCtx.createScriptProcessor(1024, 1, 1);
            scriptNode.onaudioprocess = (ev) => {
                const input = ev.inputBuffer.getChannelData(0);
                handlePcmChunk(new Float32Array(input));
            };
            source.connect(scriptNode);
            scriptNode.connect(silentGain);
            conn.captureScriptNode = scriptNode;
            return;
        }

        stopCapturePipeline(conn);
        throw new Error('No supported microphone capture pipeline available in this browser');
    },

    async publishAudio(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn || conn.disconnected) return { type: 'error', error: 'Not initialized' };
        if (!conn.connection) return { type: 'error', error: 'Not connected' };
        if (conn.publisherBroadcast) return { type: 'success' };
        if (typeof window.AudioEncoder !== 'function') {
            return {
                type: 'error',
                error: 'This browser does not support WebCodecs AudioEncoder. Use Chrome, Edge, Firefox 130+, or Safari 26+ to speak.',
            };
        }
        try {
            const Moq = this._moqModule;
            conn.state = 'publishing';
            conn.lastEncodedTimestampUs = -1;

            const broadcast = new Moq.Broadcast();
            conn.publisherBroadcast = broadcast;
            conn.connection.publish(Moq.Path.from(conn.myPubkeyHex), broadcast);

            const catalogBytes = buildEgg12CatalogBytes();
            (async () => {
                try {
                    for (;;) {
                        const request = await broadcast.requested();
                        if (!request) break;
                        if (request.track.name === 'audio/data') {
                            conn.publisherTracks.add(request.track);
                            request.track.closed.then(() => {
                                conn.publisherTracks.delete(request.track);
                                const state = conn.publisherGroupState.get(request.track);
                                if (state) {
                                    try { state.group.close(); } catch (_) {}
                                    conn.publisherGroupState.delete(request.track);
                                }
                            });
                        } else if (request.track.name === 'catalog.json') {
                            // EGG-12 broadcast catalog track.
                            try {
                                const group = request.track.appendGroup();
                                group.writeFrame(catalogBytes);
                                group.close();
                            } catch (_) {}
                        }
                    }
                } catch (e) {
                    if (conn.state === 'publishing') {
                        console.error('[MoQ Nest] Publisher requested() error:', e);
                    }
                }
            })();

            conn.audioEncoder = new AudioEncoder({
                output: (chunk, _metadata) => {
                    const buffer = new ArrayBuffer(chunk.byteLength);
                    chunk.copyTo(buffer);
                    const data = new Uint8Array(buffer);
                    const safeTs = sanitizeTimestampUs(
                        chunk.timestamp,
                        conn.lastEncodedTimestampUs,
                    );
                    conn.lastEncodedTimestampUs = safeTs;
                    const varintBytes = Moq.Varint.encode(safeTs);
                    const frame = new Uint8Array(varintBytes.length + data.length);
                    frame.set(varintBytes, 0);
                    frame.set(data, varintBytes.length);
                    for (const track of conn.publisherTracks) {
                        try { writeBatchedFrame(conn, track, frame); } catch (_) {}
                    }
                },
                error: (e) => {
                    console.error('[MoQ Nest] AudioEncoder error:', e);
                },
            });
            conn.audioEncoder.configure(AUDIO_ENCODER_CONFIG);

            await this._startMicCapture(conn);
            if (conn.disconnected || this.connections.get(publisherId) !== conn) {
                throw new Error('Disconnected during publish setup');
            }
            return { type: 'success' };
        } catch (e) {
            if (conn.audioEncoder) {
                try { conn.audioEncoder.close(); } catch (_) {}
                conn.audioEncoder = null;
            }
            stopCapturePipeline(conn);
            if (conn.publisherBroadcast) {
                try { conn.publisherBroadcast.close(); } catch (_) {}
                conn.publisherBroadcast = null;
            }
            closeOpenGroups(conn);
            conn.publisherTracks.clear();
            if (!conn.disconnected) {
                conn.state = conn.connection ? 'connected' : 'error';
                conn.error = e.message || String(e);
            }
            return { type: 'error', error: e.message || String(e) };
        }
    },

    getMicLevel(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn || conn.micMuted) return 0.0;
        return conn.micLevel || 0.0;
    },

    getAllParticipantLevels(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return {};
        const result = {};
        for (const [pk, sub] of conn.subscribers) {
            result[pk] = sub.level || 0.0;
        }
        return result;
    },

    getAllLastFrameMs(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return {};
        const result = {};
        for (const [pk, sub] of conn.subscribers) {
            result[pk] = sub.lastFrameMs || 0;
        }
        return result;
    },

    async subscribeAudio(publisherId, participantPubkey) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'error', error: 'Not initialized' };
        if (!conn.connection) return { type: 'error', error: 'Not connected' };
        if (conn.subscribers.has(participantPubkey)) return { type: 'success' };
        if (typeof window.AudioDecoder !== 'function') {
            return {
                type: 'error',
                error: 'This browser does not support WebCodecs AudioDecoder for live Nest audio.',
            };
        }
        try {
            const Moq = this._moqModule;
            const broadcast = conn.connection.consume(Moq.Path.from(participantPubkey));
            const track = broadcast.subscribe('audio/data', 128);

            const audioContext = this._getAudioContext();
            const masterGain = this._ensureMasterGain(conn);
            const gainNode = audioContext.createGain();
            const savedVol = conn.speakerVolumes.has(participantPubkey)
                ? conn.speakerVolumes.get(participantPubkey)
                : 1.0;
            gainNode.gain.value = savedVol;
            gainNode.connect(masterGain);

            const subState = {
                broadcast,
                track,
                audioContext,
                gainNode,
                audioDecoder: null,
                active: true,
                nextPlayTime: 0,
                jitterTargetS: JITTER_MIN_TARGET_S,
                cleanFrames: 0,
                lastFrameMs: 0,
                level: 0.0,
            };
            const bufferPool = [];
            const POOL_SIZE = 10;
            let decodeScratch = new Float32Array(960);
            subState.audioDecoder = new AudioDecoder({
                output: (audioData) => {
                    try {
                        const numFrames = audioData.numberOfFrames;
                        const numChannels = Math.max(1, audioData.numberOfChannels || 1);
                        const sampleRate = audioData.sampleRate;
                        if (numFrames > decodeScratch.length) {
                            decodeScratch = new Float32Array(numFrames);
                        }
                        const planeView = decodeScratch.subarray(0, numFrames);
                        let audioBuffer;
                        while (bufferPool.length > 0) {
                            const cached = bufferPool.pop();
                            if (
                                cached.numberOfFrames === numFrames &&
                                cached.numberOfChannels === numChannels &&
                                cached.sampleRate === sampleRate
                            ) {
                                audioBuffer = cached;
                                break;
                            }
                        }
                        if (!audioBuffer) {
                            audioBuffer = subState.audioContext.createBuffer(
                                numChannels,
                                numFrames,
                                sampleRate,
                            );
                        }
                        let peak = 0.0;
                        for (let ch = 0; ch < numChannels; ch++) {
                            audioData.copyTo(planeView, {
                                planeIndex: ch,
                                format: 'f32-planar',
                            });
                            for (let i = 0; i < numFrames; i++) {
                                const abs = Math.abs(planeView[i]);
                                if (abs > peak) peak = abs;
                            }
                            audioBuffer.copyToChannel(planeView, ch);
                        }
                        subState.level = peak;
                        const source = subState.audioContext.createBufferSource();
                        source.buffer = audioBuffer;
                        source.connect(subState.gainNode);
                        source.onended = () => {
                            if (bufferPool.length < POOL_SIZE) bufferPool.push(audioBuffer);
                        };
                        const now = subState.audioContext.currentTime;
                        if (subState.nextPlayTime < now + 0.005) {
                            // Underrun or initial start: adapt jitter buffer upward slightly.
                            if (subState.nextPlayTime > 0) {
                                subState.jitterTargetS = Math.min(
                                    JITTER_MAX_TARGET_S,
                                    subState.jitterTargetS + 0.015,
                                );
                            }
                            subState.cleanFrames = 0;
                            subState.nextPlayTime = now + subState.jitterTargetS;
                        } else if (subState.nextPlayTime > now + JITTER_DRIFT_MAX_S) {
                            // Clock ran far ahead: resync tightly.
                            subState.nextPlayTime = now + subState.jitterTargetS;
                        } else {
                            // Smooth steady stream: gently relax jitter target back to floor.
                            subState.cleanFrames += 1;
                            if (subState.cleanFrames > 150 && subState.jitterTargetS > JITTER_MIN_TARGET_S) {
                                subState.jitterTargetS = Math.max(
                                    JITTER_MIN_TARGET_S,
                                    subState.jitterTargetS - 0.005,
                                );
                                subState.cleanFrames = 0;
                            }
                        }
                        source.start(subState.nextPlayTime);
                        subState.nextPlayTime += audioBuffer.duration;
                    } catch (e) {
                        console.warn('[MoQ Nest] Audio playback error:', e);
                    }
                    audioData.close();
                },
                error: (e) => {
                    console.error('[MoQ Nest] AudioDecoder error:', e);
                },
            });
            subState.audioDecoder.configure({
                codec: 'opus',
                sampleRate: 48000,
                numberOfChannels: 1,
            });
            (async () => {
                try {
                    let lastDecodedTsUs = -1;
                    while (subState.active) {
                        const frame = await track.readFrame();
                        if (!subState.active || !frame) break;
                        subState.lastFrameMs = Date.now();
                        const [timestampUs, payload] = Moq.Varint.decode(frame);
                        if (subState.audioDecoder.state === 'configured') {
                            const safeTs = sanitizeTimestampUs(timestampUs, lastDecodedTsUs);
                            lastDecodedTsUs = safeTs;
                            const data = new EncodedAudioChunk({
                                type: 'key',
                                timestamp: safeTs,
                                data: payload,
                            });
                            subState.audioDecoder.decode(data);
                        }
                    }
                } catch (e) {
                    if (subState.active) {
                        console.error('[MoQ Nest] Subscription read error:', e);
                    }
                }
            })();
            conn.subscribers.set(participantPubkey, subState);
            if (!conn.participantTracks.includes(participantPubkey)) {
                conn.participantTracks.push(participantPubkey);
            }
            return { type: 'success' };
        } catch (e) {
            return { type: 'error', error: e.message || String(e) };
        }
    },

    getLastFrameMs(publisherId, participantPubkey) {
        const conn = this._getConnection(publisherId);
        if (!conn) return 0;
        const sub = conn.subscribers.get(participantPubkey);
        return sub ? sub.lastFrameMs : 0;
    },

    setVolume(publisherId, participantPubkey, volume) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'error', error: 'Not initialized' };
        const clamped = Number.isFinite(volume) ? Math.max(0.0, Math.min(2.0, volume)) : 1.0;
        conn.speakerVolumes.set(participantPubkey, clamped);
        const sub = conn.subscribers.get(participantPubkey);
        if (sub && sub.gainNode) {
            sub.gainNode.gain.value = clamped;
        }
        return { type: 'success' };
    },

    setMasterVolume(publisherId, volume) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'success' };
        const clamped = Number.isFinite(volume) ? Math.max(0.0, Math.min(1.5, volume)) : 1.0;
        conn.masterVolume = clamped;
        if (conn.masterGainNode) {
            conn.masterGainNode.gain.value = conn.isDeafened ? 0.0 : clamped;
        }
        return { type: 'success' };
    },

    setDeafened(publisherId, deafened) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'success' };
        conn.isDeafened = !!deafened;
        if (conn.masterGainNode) {
            conn.masterGainNode.gain.value = conn.isDeafened ? 0.0 : conn.masterVolume;
        }
        return { type: 'success' };
    },

    async listAudioInputDevices() {
        if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) {
            return [];
        }
        try {
            const devices = await navigator.mediaDevices.enumerateDevices();
            const inputs = devices.filter((d) => d.kind === 'audioinput');
            return inputs.map((d, idx) => ({
                deviceId: d.deviceId || '',
                label: (d.label && d.label.trim()) ? d.label.trim() : `Microphone ${idx + 1}`,
            }));
        } catch (e) {
            console.warn('[MoQ Nest] Failed to enumerate audio devices:', e);
            return [];
        }
    },

    async setInputDevice(publisherId, deviceId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'success' };
        conn.selectedDeviceId = deviceId || null;
        if (conn.publisherBroadcast && conn.audioEncoder) {
            try {
                await this._startMicCapture(conn);
                if (!conn.micMuted && conn.audioEncoder.state === 'unconfigured') {
                    conn.audioEncoder.configure(AUDIO_ENCODER_CONFIG);
                }
            } catch (e) {
                return { type: 'error', error: e.message || String(e) };
            }
        }
        return { type: 'success' };
    },

    async unsubscribeAudio(publisherId, participantPubkey) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'success' };
        const subState = conn.subscribers.get(participantPubkey);
        if (subState) {
            subState.active = false;
            try { if (subState.track) subState.track.close(); } catch (_) {}
            try { if (subState.broadcast) subState.broadcast.close(); } catch (_) {}
            try { if (subState.audioDecoder) subState.audioDecoder.close(); } catch (_) {}
            try { if (subState.gainNode) subState.gainNode.disconnect(); } catch (_) {}
            conn.subscribers.delete(participantPubkey);
            conn.participantTracks = conn.participantTracks.filter(t => t !== participantPubkey);
        }
        return { type: 'success' };
    },

    async mute(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'error', error: 'Not initialized' };
        conn.micMuted = true;
        conn.micLevel = 0.0;
        // EGG-03 rule 8: mute = stop publishing. FIN any open batch group so
        // listeners see a clean boundary instead of a stalled half-group.
        closeOpenGroups(conn);
        if (conn.audioEncoder && conn.audioEncoder.state === 'configured') {
            try { conn.audioEncoder.reset(); } catch (_) {}
        }
        return { type: 'success' };
    },

    async unmute(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'error', error: 'Not initialized' };
        conn.micMuted = false;
        if (conn.audioEncoder && conn.audioEncoder.state === 'unconfigured') {
            try {
                conn.audioEncoder.configure(AUDIO_ENCODER_CONFIG);
            } catch (e) {
                console.error('[MoQ Nest] unmute re-configure failed:', e);
            }
        }
        return { type: 'success' };
    },

    async disconnect(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return { type: 'success' };
        conn.disconnected = true;
        conn.captureGen = (conn.captureGen || 0) + 1;
        this.connections.delete(publisherId);
        try {
            for (const [_pubkey, sub] of conn.subscribers.entries()) {
                sub.active = false;
                try { if (sub.track) sub.track.close(); } catch (_) {}
                try { if (sub.broadcast) sub.broadcast.close(); } catch (_) {}
                try { if (sub.audioDecoder) sub.audioDecoder.close(); } catch (_) {}
                try { if (sub.gainNode) sub.gainNode.disconnect(); } catch (_) {}
            }
            conn.subscribers.clear();
            if (conn.masterGainNode) {
                try { conn.masterGainNode.disconnect(); } catch (_) {}
                conn.masterGainNode = null;
                conn.masterGainContext = null;
            }
            if (conn.audioEncoder) {
                try { conn.audioEncoder.close(); } catch (_) {}
                conn.audioEncoder = null;
            }
            stopCapturePipeline(conn);
            if (conn.publisherBroadcast) {
                try { conn.publisherBroadcast.close(); } catch (_) {}
                conn.publisherBroadcast = null;
            }
            closeOpenGroups(conn);
            conn.publisherTracks.clear();
            if (conn.connection) {
                try { conn.connection.close(); } catch (_) {}
                conn.connection = null;
            }
            conn.announceTask = null;
            conn.announcedParticipants = [];
            conn.state = 'disconnected';
            conn.error = null;
            conn.participantTracks = [];
            conn.micLevel = 0.0;
        } catch (e) {
            console.error('[MoQ Nest] Disconnect error:', e);
        }
        if (this.connections.get(publisherId) === conn) {
            this.connections.delete(publisherId);
        }
        if (this.connections.size === 0) {
            await this._releaseSharedResources();
        }
        return { type: 'success' };
    },

    async destroy() {
        const ids = Array.from(this.connections.keys());
        for (const id of ids) {
            await this.disconnect(id);
        }
        await this._releaseSharedResources();
        return { type: 'success' };
    },

    getConnectionState(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return 'disconnected';
        return conn.state;
    },

    getParticipantTracks(publisherId) {
        const conn = this._getConnection(publisherId);
        if (!conn) return [];
        return conn.participantTracks;
    },
};
