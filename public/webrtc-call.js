// Lazy-loaded zero-dependency WebRTC call engine for nostr.blue.
// Works across Web WASM, Desktop WebKitGTK, and Android WebView via JSON-safe APIs.
// Idempotent when injected more than once.

(function () {
    if (window.__nostrBlueWebRtc && window.__nostrBlueWebRtc.__version === 1) {
        return;
    }

    const DEFAULT_STUN_SERVERS = [
        {
            urls: [
                'stun:stun.l.google.com:19302',
                'stun:stun.cloudflare.com:3478',
            ],
        },
    ];

    const MAX_PENDING_EVENTS = 512;
    const MAX_EARLY_CANDIDATES_PER_PEER = 128;
    const STATS_INTERVAL_MS = 4000;
    const DISCONNECT_RESTART_DELAY_MS = 2500;
    const ICE_RESTART_TIMEOUT_MS = 12000;

    function formatError(err) {
        if (!err) return 'Unknown WebRTC error';
        if (typeof err === 'string') return err;
        if (err.name && err.message) return `${err.name}: ${err.message}`;
        return String(err.message || err);
    }

    function isTurnUrl(url) {
        if (typeof url !== 'string') return false;
        const lower = url.trim().toLowerCase();
        return lower.startsWith('turn:') || lower.startsWith('turns:');
    }

    function normalizeIceServers(iceServers, relayOnly) {
        const input = Array.isArray(iceServers) ? iceServers : [];
        const normalized = [];

        for (const entry of input) {
            if (!entry) continue;
            const rawUrls = Array.isArray(entry.urls)
                ? entry.urls
                : typeof entry.urls === 'string'
                  ? [entry.urls]
                  : [];
            const filteredUrls = rawUrls
                .map((u) => (typeof u === 'string' ? u.trim() : ''))
                .filter((u) => u.length > 0 && (!relayOnly || isTurnUrl(u)));
            if (filteredUrls.length === 0) continue;

            const server = { urls: filteredUrls };
            if (typeof entry.username === 'string' && entry.username.length > 0) {
                server.username = entry.username;
            }
            if (typeof entry.credential === 'string' && entry.credential.length > 0) {
                server.credential = entry.credential;
            }
            normalized.push(server);
        }

        if (relayOnly) {
            if (normalized.length === 0) {
                return {
                    error: 'Relay-only mode requires at least one configured TURN server.',
                };
            }
            return { iceServers: normalized };
        }

        if (normalized.length === 0) {
            return { iceServers: DEFAULT_STUN_SERVERS };
        }
        return { iceServers: normalized };
    }

    function applySinkId(el, deviceId) {
        if (!el || !deviceId || typeof el.setSinkId !== 'function') {
            return;
        }
        try {
            const p = el.setSinkId(deviceId);
            if (p && typeof p.catch === 'function') {
                p.catch(() => {});
            }
        } catch (_) {}
    }

    function safePlay(el) {
        if (!el || typeof el.play !== 'function') return;
        try {
            const p = el.play();
            if (p && typeof p.catch === 'function') {
                p.catch(() => {});
            }
        } catch (_) {}
    }

    class NostrBlueWebRtcController {
        constructor() {
            this.__version = 1;
            this.localStream = null;
            this.screenStream = null;
            this.peers = new Map();
            this.earlyCandidates = new Map();
            this.peerBindings = new Map();
            this.pendingEvents = [];
            this.localElementId = null;
            this.audioMuted = false;
            this.videoEnabled = false;
            this.audioOutputDeviceId = null;
            this.teardownEpoch = 0;
            this.mediaRequestId = 0;
        }

        _pushEvent(ev) {
            if (this.pendingEvents.length >= MAX_PENDING_EVENTS) {
                this.pendingEvents.shift();
            }
            this.pendingEvents.push(ev);
        }

        _activeLocalVideoTrack() {
            if (this.screenStream) {
                const screenTrack = this.screenStream
                    .getVideoTracks()
                    .find((t) => t.readyState === 'live');
                if (screenTrack) return screenTrack;
            }
            if (this.localStream) {
                const camTrack = this.localStream
                    .getVideoTracks()
                    .find((t) => t.readyState === 'live');
                if (camTrack) return camTrack;
            }
            return null;
        }

        _activeLocalAudioTrack() {
            if (!this.localStream) return null;
            return (
                this.localStream
                    .getAudioTracks()
                    .find((t) => t.readyState === 'live') || null
            );
        }

        _refreshLocalElement() {
            if (!this.localElementId) return;
            const el = document.getElementById(this.localElementId);
            if (!el) return;
            const stream = this.screenStream || this.localStream || null;
            el.muted = true;
            el.playsInline = true;
            el.autoplay = true;
            if (el.srcObject !== stream) {
                el.srcObject = stream;
            }
            if (stream) {
                safePlay(el);
            }
        }

        _refreshPeerElement(peerPubkey) {
            const elementId = this.peerBindings.get(peerPubkey);
            if (!elementId) return;
            const el = document.getElementById(elementId);
            if (!el) return;
            const peer = this.peers.get(peerPubkey);
            const stream = peer ? peer.remoteStream : null;
            el.playsInline = true;
            el.autoplay = true;
            if (el.srcObject !== stream) {
                el.srcObject = stream;
            }
            if (this.audioOutputDeviceId) {
                applySinkId(el, this.audioOutputDeviceId);
            }
            if (stream) {
                safePlay(el);
            }
        }

        _clearPeerElement(peerPubkey) {
            const elementId = this.peerBindings.get(peerPubkey);
            if (!elementId) return;
            const el = document.getElementById(elementId);
            if (el) {
                try {
                    el.srcObject = null;
                } catch (_) {}
            }
        }

        _emitRemoteTrackState(peerPubkey, peer, forceHasVideo) {
            const hasVideo =
                typeof forceHasVideo === 'boolean'
                    ? forceHasVideo
                    : peer.remoteStream
                          .getVideoTracks()
                          .some((t) => t.readyState === 'live' && !t.muted);
            this._pushEvent({
                type: 'remote_track',
                peer_pubkey: peerPubkey,
                has_video: hasVideo,
            });
        }

        async _flushEarlyCandidates(peerPubkey, peer) {
            const queued = this.earlyCandidates.get(peerPubkey);
            if (!queued || queued.length === 0) return;
            this.earlyCandidates.delete(peerPubkey);
            for (const cand of queued) {
                if (!peer.active || peer.pc.signalingState === 'closed') break;
                try {
                    await peer.pc.addIceCandidate(cand);
                } catch (err) {
                    this._pushEvent({
                        type: 'error',
                        message: `Failed adding queued ICE candidate for ${peerPubkey}: ${formatError(err)}`,
                    });
                }
            }
        }

        async _triggerRenegotiation(peerPubkey, peer, iceRestart) {
            if (!peer || !peer.active) return false;
            const pc = peer.pc;
            if (pc.signalingState === 'closed') return false;
            if (peer.makingOffer) return false;
            if (!iceRestart && pc.signalingState !== 'stable') return false;
            const epoch = this.teardownEpoch;
            peer.makingOffer = true;
            try {
                const offer = await pc.createOffer(
                    iceRestart ? { iceRestart: true } : undefined
                );
                if (
                    !peer.active ||
                    this.teardownEpoch !== epoch ||
                    pc.signalingState === 'closed'
                ) {
                    return false;
                }
                await pc.setLocalDescription(offer);
                if (
                    !peer.active ||
                    this.teardownEpoch !== epoch ||
                    pc.signalingState === 'closed'
                ) {
                    return false;
                }
                const desc = pc.localDescription;
                if (desc && desc.sdp) {
                    this._pushEvent({
                        type: 'renegotiation_needed',
                        peer_pubkey: peerPubkey,
                        sdp: desc.sdp,
                        sdp_type: desc.type || 'offer',
                    });
                    return true;
                }
                return false;
            } catch (err) {
                this._pushEvent({
                    type: 'error',
                    message: `Renegotiation failed for ${peerPubkey}: ${formatError(err)}`,
                });
                return false;
            } finally {
                peer.makingOffer = false;
            }
        }

        _startStatsSampler(peerPubkey, peer) {
            if (peer.statsTimer) {
                clearInterval(peer.statsTimer);
                peer.statsTimer = null;
            }
            peer.prevPacketsLost = 0;
            peer.prevPacketsRecv = 0;
            peer.lastQuality = null;

            peer.statsTimer = setInterval(async () => {
                if (!peer.active || !peer.pc || peer.pc.signalingState === 'closed') {
                    if (peer.statsTimer) {
                        clearInterval(peer.statsTimer);
                        peer.statsTimer = null;
                    }
                    return;
                }
                const connState = peer.pc.connectionState || peer.pc.iceConnectionState;
                if (connState !== 'connected' && connState !== 'completed') {
                    return;
                }
                try {
                    const stats = await peer.pc.getStats();
                    let rttSec = null;
                    let totalLost = 0;
                    let totalRecv = 0;
                    let maxJitter = 0;

                    stats.forEach((report) => {
                        if (
                            report.type === 'candidate-pair' &&
                            (report.state === 'succeeded' || report.nominated) &&
                            typeof report.currentRoundTripTime === 'number'
                        ) {
                            rttSec = report.currentRoundTripTime;
                        } else if (report.type === 'inbound-rtp') {
                            if (typeof report.packetsLost === 'number' && report.packetsLost > 0) {
                                totalLost += report.packetsLost;
                            }
                            if (typeof report.packetsReceived === 'number' && report.packetsReceived > 0) {
                                totalRecv += report.packetsReceived;
                            }
                            if (typeof report.jitter === 'number' && report.jitter > maxJitter) {
                                maxJitter = report.jitter;
                            }
                        }
                    });

                    const deltaLost = Math.max(0, totalLost - peer.prevPacketsLost);
                    const deltaRecv = Math.max(0, totalRecv - peer.prevPacketsRecv);
                    peer.prevPacketsLost = totalLost;
                    peer.prevPacketsRecv = totalRecv;

                    const totalDelta = deltaLost + deltaRecv;
                    const lossRatio = totalDelta > 0 ? deltaLost / totalDelta : 0;

                    let quality = 'good';
                    if (
                        (rttSec !== null && rttSec > 0.35) ||
                        lossRatio > 0.08 ||
                        maxJitter > 0.08
                    ) {
                        quality = 'poor';
                    } else if (
                        (rttSec !== null && rttSec > 0.15) ||
                        lossRatio > 0.02 ||
                        maxJitter > 0.03
                    ) {
                        quality = 'fair';
                    }

                    if (quality !== peer.lastQuality) {
                        peer.lastQuality = quality;
                        this._pushEvent({
                            type: 'quality',
                            peer_pubkey: peerPubkey,
                            quality,
                        });
                    }
                } catch (_) {
                    // Ignore transient getStats errors on closing connections.
                }
            }, STATS_INTERVAL_MS);
        }

        _clearIceRestartTimer(peer) {
            if (peer.iceRestartTimer) {
                clearTimeout(peer.iceRestartTimer);
                peer.iceRestartTimer = null;
            }
        }

        _emitTerminalFailure(peerPubkey, peer) {
            if (!peer.active) return;
            this._clearIceRestartTimer(peer);
            if (peer.disconnectTimer) {
                clearTimeout(peer.disconnectTimer);
                peer.disconnectTimer = null;
            }
            peer.iceRestartInProgress = false;
            peer.iceRestartSawProgress = false;
            if (peer.lastReportedState !== 'failed') {
                peer.lastReportedState = 'failed';
                this._pushEvent({
                    type: 'connection_state',
                    peer_pubkey: peerPubkey,
                    state: 'failed',
                });
            }
        }

        _beginIceRestart(peerPubkey, peer) {
            if (!peer.active || peer.iceRestarted) return;
            if (peer.disconnectTimer) {
                clearTimeout(peer.disconnectTimer);
                peer.disconnectTimer = null;
            }
            this._clearIceRestartTimer(peer);
            peer.iceRestarted = true;
            peer.iceRestartInProgress = true;
            peer.iceRestartSawProgress = false;
            peer.lastReportedState = 'restarting';
            this._pushEvent({
                type: 'connection_state',
                peer_pubkey: peerPubkey,
                state: 'restarting',
            });

            const epoch = this.teardownEpoch;
            peer.iceRestartTimer = setTimeout(() => {
                peer.iceRestartTimer = null;
                if (!peer.active || this.teardownEpoch !== epoch) return;
                const cur = peer.pc.connectionState || peer.pc.iceConnectionState;
                if (cur === 'connected' || cur === 'completed') {
                    return;
                }
                this._emitTerminalFailure(peerPubkey, peer);
            }, ICE_RESTART_TIMEOUT_MS);

            this._triggerRenegotiation(peerPubkey, peer, true)
                .then((started) => {
                    if (!started && peer.active && this.teardownEpoch === epoch && peer.iceRestartInProgress) {
                        const cur = peer.pc.connectionState || peer.pc.iceConnectionState;
                        if (cur !== 'connected' && cur !== 'completed' && !peer.makingOffer) {
                            this._emitTerminalFailure(peerPubkey, peer);
                        }
                    }
                })
                .catch(() => {
                    if (peer.active && this.teardownEpoch === epoch && peer.iceRestartInProgress) {
                        this._emitTerminalFailure(peerPubkey, peer);
                    }
                });
        }

        _handleConnectionState(peerPubkey, peer, rawState) {
            if (!peer.active) return;
            const state = rawState === 'completed' ? 'connected' : rawState;
            if (!state) return;

            if (
                peer.iceRestartInProgress &&
                (state === 'checking' || state === 'connecting' || state === 'new')
            ) {
                peer.iceRestartSawProgress = true;
                return;
            }

            if (state === 'failed') {
                if (!peer.iceRestarted) {
                    this._beginIceRestart(peerPubkey, peer);
                    return;
                }
                if (peer.iceRestartInProgress && !peer.iceRestartSawProgress) {
                    // Paired connectionState/iceConnectionState callback from the same
                    // initial failure before ICE restart transitions back to checking.
                    return;
                }
                this._emitTerminalFailure(peerPubkey, peer);
                return;
            }

            if (state === 'disconnected' && peer.iceRestartInProgress) {
                return;
            }

            if (state === peer.lastReportedState) return;
            peer.lastReportedState = state;

            this._pushEvent({
                type: 'connection_state',
                peer_pubkey: peerPubkey,
                state,
            });

            if (state === 'connected') {
                peer.iceRestarted = false;
                peer.iceRestartInProgress = false;
                peer.iceRestartSawProgress = false;
                this._clearIceRestartTimer(peer);
                if (peer.disconnectTimer) {
                    clearTimeout(peer.disconnectTimer);
                    peer.disconnectTimer = null;
                }
            } else if (state === 'closed') {
                this._clearIceRestartTimer(peer);
                if (peer.disconnectTimer) {
                    clearTimeout(peer.disconnectTimer);
                    peer.disconnectTimer = null;
                }
                peer.iceRestartInProgress = false;
                this._pushEvent({
                    type: 'peer_ended',
                    peer_pubkey: peerPubkey,
                });
            } else if (state === 'disconnected') {
                if (!peer.disconnectTimer && peer.active && !peer.iceRestarted) {
                    peer.disconnectTimer = setTimeout(() => {
                        peer.disconnectTimer = null;
                        if (!peer.active || peer.iceRestarted) return;
                        const cur =
                            peer.pc.connectionState || peer.pc.iceConnectionState;
                        if (cur === 'disconnected' || cur === 'failed') {
                            this._beginIceRestart(peerPubkey, peer);
                        }
                    }, DISCONNECT_RESTART_DELAY_MS);
                }
            }
        }

        _ensurePeer(peerPubkey, iceServers, relayOnly) {
            const existing = this.peers.get(peerPubkey);
            if (existing && existing.active && existing.pc.signalingState !== 'closed') {
                return { peer: existing };
            }
            if (existing) {
                this._disposePeerEntry(peerPubkey, existing);
            }

            if (typeof RTCPeerConnection === 'undefined') {
                return {
                    error: 'WebRTC (RTCPeerConnection) is not supported in this environment.',
                };
            }

            const iceResult = normalizeIceServers(iceServers, !!relayOnly);
            if (iceResult.error) {
                return { error: iceResult.error };
            }

            const config = {
                iceServers: iceResult.iceServers,
                iceTransportPolicy: relayOnly ? 'relay' : 'all',
            };

            const pc = new RTCPeerConnection(config);
            const remoteStream = new MediaStream();
            const peer = {
                pc,
                remoteStream,
                videoSender: null,
                audioSender: null,
                statsTimer: null,
                disconnectTimer: null,
                iceRestartTimer: null,
                iceRestarted: false,
                iceRestartInProgress: false,
                iceRestartSawProgress: false,
                active: true,
                makingOffer: false,
                lastReportedState: null,
                lastQuality: null,
                prevPacketsLost: 0,
                prevPacketsRecv: 0,
            };

            pc.onicecandidate = (ev) => {
                if (!peer.active) return;
                if (ev.candidate && ev.candidate.candidate) {
                    this._pushEvent({
                        type: 'ice_candidate',
                        peer_pubkey: peerPubkey,
                        candidate: ev.candidate.candidate,
                        sdp_mid: ev.candidate.sdpMid ?? null,
                        sdp_m_line_index:
                            typeof ev.candidate.sdpMLineIndex === 'number'
                                ? ev.candidate.sdpMLineIndex
                                : null,
                    });
                }
            };

            pc.onconnectionstatechange = () => {
                this._handleConnectionState(peerPubkey, peer, pc.connectionState);
            };

            pc.oniceconnectionstatechange = () => {
                // Fallback for WebKitGTK builds where iceConnectionState updates ahead of connectionState.
                const iceState = pc.iceConnectionState;
                if (
                    iceState === 'connected' ||
                    iceState === 'completed' ||
                    iceState === 'disconnected' ||
                    iceState === 'failed' ||
                    iceState === 'closed' ||
                    (peer.iceRestartInProgress && iceState === 'checking')
                ) {
                    this._handleConnectionState(peerPubkey, peer, iceState);
                }
            };

            pc.ontrack = (ev) => {
                if (!peer.active || !ev.track) return;
                const track = ev.track;
                if (!peer.remoteStream.getTracks().some((t) => t.id === track.id)) {
                    peer.remoteStream.addTrack(track);
                }
                const isVideoTrack = track.kind === 'video';
                track.onended = () => {
                    if (peer.active) {
                        this._emitRemoteTrackState(peerPubkey, peer);
                    }
                };
                track.onmute = () => {
                    if (peer.active) {
                        this._emitRemoteTrackState(peerPubkey, peer);
                    }
                };
                track.onunmute = () => {
                    if (peer.active) {
                        this._emitRemoteTrackState(peerPubkey, peer);
                    }
                };
                this._refreshPeerElement(peerPubkey);
                const hasLiveVideo =
                    isVideoTrack ||
                    peer.remoteStream
                        .getVideoTracks()
                        .some((t) => t.readyState === 'live');
                this._emitRemoteTrackState(peerPubkey, peer, hasLiveVideo);
            };

            this.peers.set(peerPubkey, peer);
            this._startStatsSampler(peerPubkey, peer);
            return { peer };
        }

        _attachLocalTracksToPeer(peer) {
            const pc = peer.pc;
            const audioTrack = this._activeLocalAudioTrack();
            const videoTrack = this._activeLocalVideoTrack();
            const stream = this.localStream || new MediaStream();
            let addedNewTrack = false;

            if (audioTrack) {
                if (peer.audioSender) {
                    if (peer.audioSender.track !== audioTrack) {
                        peer.audioSender.replaceTrack(audioTrack).catch(() => {});
                    }
                } else {
                    peer.audioSender = pc.addTrack(audioTrack, stream);
                    addedNewTrack = true;
                }
            }

            if (videoTrack) {
                const videoStream =
                    this.screenStream &&
                    this.screenStream.getVideoTracks().includes(videoTrack)
                        ? this.screenStream
                        : stream;
                if (peer.videoSender) {
                    if (peer.videoSender.track !== videoTrack) {
                        peer.videoSender.replaceTrack(videoTrack).catch(() => {});
                    }
                } else {
                    peer.videoSender = pc.addTrack(videoTrack, videoStream);
                    addedNewTrack = true;
                }
            }

            return addedNewTrack;
        }

        _disposePeerEntry(peerPubkey, peer) {
            peer.active = false;
            if (peer.statsTimer) {
                clearInterval(peer.statsTimer);
                peer.statsTimer = null;
            }
            if (peer.disconnectTimer) {
                clearTimeout(peer.disconnectTimer);
                peer.disconnectTimer = null;
            }
            this._clearIceRestartTimer(peer);
            peer.iceRestartInProgress = false;
            this._clearPeerElement(peerPubkey);
            if (peer.pc) {
                try {
                    peer.pc.onicecandidate = null;
                    peer.pc.onconnectionstatechange = null;
                    peer.pc.oniceconnectionstatechange = null;
                    peer.pc.ontrack = null;
                    peer.pc.close();
                } catch (_) {}
            }
            if (peer.remoteStream) {
                try {
                    peer.remoteStream.getTracks().forEach((t) => {
                        try {
                            t.onended = null;
                            t.onmute = null;
                            t.onunmute = null;
                            t.stop();
                        } catch (_) {}
                    });
                } catch (_) {}
            }
            this.peers.delete(peerPubkey);
            this.earlyCandidates.delete(peerPubkey);
        }

        async startLocalMedia(video, audioDeviceId, videoDeviceId) {
            try {
                if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
                    return {
                        ok: false,
                        error: 'Media capture (getUserMedia) is not supported in this browser or WebView.',
                    };
                }

                const reqId = ++this.mediaRequestId;
                const epoch = this.teardownEpoch;

                if (this.localStream) {
                    this.localStream.getTracks().forEach((t) => {
                        try {
                            t.stop();
                        } catch (_) {}
                    });
                    this.localStream = null;
                }

                const audioConstraints = {
                    echoCancellation: true,
                    noiseSuppression: true,
                    autoGainControl: true,
                };
                if (audioDeviceId) {
                    audioConstraints.deviceId = { ideal: audioDeviceId };
                }

                let videoConstraints = false;
                if (video) {
                    videoConstraints = {
                        width: { ideal: 1280 },
                        height: { ideal: 720 },
                        frameRate: { ideal: 30 },
                    };
                    if (videoDeviceId) {
                        videoConstraints.deviceId = { ideal: videoDeviceId };
                    }
                }

                const stream = await navigator.mediaDevices.getUserMedia({
                    audio: audioConstraints,
                    video: videoConstraints,
                });

                if (this.teardownEpoch !== epoch || this.mediaRequestId !== reqId) {
                    stream.getTracks().forEach((t) => {
                        try {
                            t.stop();
                        } catch (_) {}
                    });
                    return {
                        ok: false,
                        error: 'Media capture superseded by call teardown or newer request.',
                    };
                }

                this.localStream = stream;
                this.audioMuted = false;
                this.videoEnabled = !!video;

                stream.getAudioTracks().forEach((t) => {
                    t.enabled = !this.audioMuted;
                });
                stream.getVideoTracks().forEach((t) => {
                    t.enabled = this.videoEnabled;
                });

                for (const [peerPubkey, peer] of this.peers.entries()) {
                    if (this.teardownEpoch !== epoch) {
                        return {
                            ok: false,
                            error: 'Call torn down while attaching media tracks.',
                        };
                    }
                    const added = this._attachLocalTracksToPeer(peer);
                    if (added && peer.pc.signalingState === 'stable') {
                        await this._triggerRenegotiation(peerPubkey, peer, false);
                    }
                }

                this._refreshLocalElement();
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async createOffer(peerPubkey, iceServers, relayOnly) {
            try {
                const epoch = this.teardownEpoch;
                const { peer, error } = this._ensurePeer(
                    peerPubkey,
                    iceServers,
                    relayOnly
                );
                if (error) return { ok: false, error };

                this._attachLocalTracksToPeer(peer);
                const offer = await peer.pc.createOffer();
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down during createOffer.' };
                }
                await peer.pc.setLocalDescription(offer);
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down during setLocalDescription.' };
                }
                const sdp = peer.pc.localDescription
                    ? peer.pc.localDescription.sdp
                    : offer.sdp;
                return { ok: true, sdp };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async acceptOfferCreateAnswer(peerPubkey, remoteSdp, iceServers, relayOnly) {
            try {
                const epoch = this.teardownEpoch;
                const { peer, error } = this._ensurePeer(
                    peerPubkey,
                    iceServers,
                    relayOnly
                );
                if (error) return { ok: false, error };

                await peer.pc.setRemoteDescription({
                    type: 'offer',
                    sdp: remoteSdp,
                });
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down during setRemoteDescription.' };
                }
                await this._flushEarlyCandidates(peerPubkey, peer);
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down while flushing ICE candidates.' };
                }
                this._attachLocalTracksToPeer(peer);

                const answer = await peer.pc.createAnswer();
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down during createAnswer.' };
                }
                await peer.pc.setLocalDescription(answer);
                if (this.teardownEpoch !== epoch || !peer.active) {
                    return { ok: false, error: 'Call torn down during setLocalDescription.' };
                }
                const sdp = peer.pc.localDescription
                    ? peer.pc.localDescription.sdp
                    : answer.sdp;
                return { ok: true, sdp };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async applyRemoteAnswer(peerPubkey, remoteSdp) {
            try {
                const peer = this.peers.get(peerPubkey);
                if (!peer || !peer.active) {
                    return {
                        ok: false,
                        error: `No active peer connection for ${peerPubkey}`,
                    };
                }
                await peer.pc.setRemoteDescription({
                    type: 'answer',
                    sdp: remoteSdp,
                });
                await this._flushEarlyCandidates(peerPubkey, peer);
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async applyRenegotiate(
            peerPubkey,
            remoteSdp,
            sdpType,
            _iceServers,
            _relayOnly,
            polite
        ) {
            try {
                const epoch = this.teardownEpoch;
                const normalizedType = (sdpType || 'offer').toLowerCase();
                // P0-21: Never create a brand-new RTCPeerConnection for an unknown peer
                // from a renegotiate message.
                const peer = this.peers.get(peerPubkey);
                if (!peer || !peer.active || peer.pc.signalingState === 'closed') {
                    return {
                        ok: false,
                        error: `Rejected renegotiation for unknown or inactive peer ${peerPubkey}`,
                    };
                }

                if (normalizedType === 'rollback') {
                    if (peer.pc.signalingState !== 'stable') {
                        await peer.pc.setLocalDescription({ type: 'rollback' });
                    }
                    return { ok: true, answer_sdp: null };
                }

                if (normalizedType === 'offer') {
                    const isPolite = polite !== false;
                    const hasCollision =
                        peer.makingOffer ||
                        peer.pc.signalingState === 'have-local-offer';
                    if (hasCollision) {
                        if (!isPolite) {
                            // Impolite (higher pubkey) wins glare: ignore colliding remote offer.
                            return { ok: true, ignored_glare: true, answer_sdp: null };
                        }
                        // Polite (lower pubkey) loses glare: drop any unsent local offer
                        // queued for this peer before rolling back.
                        this.pendingEvents = this.pendingEvents.filter(
                            (ev) =>
                                !(
                                    ev &&
                                    ev.type === 'renegotiation_needed' &&
                                    ev.peer_pubkey === peerPubkey
                                )
                        );
                        if (peer.pc.signalingState !== 'stable') {
                            await peer.pc.setLocalDescription({ type: 'rollback' });
                        }
                    }
                    if (this.teardownEpoch !== epoch || !peer.active) {
                        return { ok: false, error: 'Call torn down during renegotiation.' };
                    }
                    await peer.pc.setRemoteDescription({
                        type: 'offer',
                        sdp: remoteSdp,
                    });
                    if (this.teardownEpoch !== epoch || !peer.active) {
                        return { ok: false, error: 'Call torn down during renegotiation.' };
                    }
                    await this._flushEarlyCandidates(peerPubkey, peer);
                    if (this.teardownEpoch !== epoch || !peer.active) {
                        return { ok: false, error: 'Call torn down during renegotiation.' };
                    }
                    this._attachLocalTracksToPeer(peer);
                    const answer = await peer.pc.createAnswer();
                    if (this.teardownEpoch !== epoch || !peer.active) {
                        return { ok: false, error: 'Call torn down during renegotiation.' };
                    }
                    await peer.pc.setLocalDescription(answer);
                    const answerSdp = peer.pc.localDescription
                        ? peer.pc.localDescription.sdp
                        : answer.sdp;
                    return { ok: true, answer_sdp: answerSdp };
                }

                if (normalizedType === 'answer' || normalizedType === 'pranswer') {
                    await peer.pc.setRemoteDescription({
                        type: normalizedType,
                        sdp: remoteSdp,
                    });
                    if (this.teardownEpoch !== epoch || !peer.active) {
                        return { ok: false, error: 'Call torn down during renegotiation.' };
                    }
                    await this._flushEarlyCandidates(peerPubkey, peer);
                    return { ok: true, answer_sdp: null };
                }

                return {
                    ok: false,
                    error: `Unsupported renegotiation SDP type: ${sdpType}`,
                };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async rollbackLocalDescription(peerPubkey) {
            try {
                const peer = this.peers.get(peerPubkey);
                if (!peer || !peer.active || peer.pc.signalingState === 'stable') {
                    return { ok: true };
                }
                await peer.pc.setLocalDescription({ type: 'rollback' });
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async addRemoteIceCandidate(peerPubkey, candidate, sdpMid, sdpMLineIndex) {
            try {
                // End-of-candidates marker (empty candidate string) is safe to skip on
                // engines like WebKitGTK that throw on empty candidate objects.
                if (!candidate) {
                    return { ok: true };
                }
                const init = {
                    candidate,
                    sdpMid: sdpMid ?? null,
                    sdpMLineIndex:
                        typeof sdpMLineIndex === 'number' ? sdpMLineIndex : null,
                };
                const peer = this.peers.get(peerPubkey);
                if (!peer || !peer.active || !peer.pc.remoteDescription) {
                    let list = this.earlyCandidates.get(peerPubkey);
                    if (!list) {
                        list = [];
                        this.earlyCandidates.set(peerPubkey, list);
                    }
                    if (list.length < MAX_EARLY_CANDIDATES_PER_PEER) {
                        list.push(init);
                    }
                    return { ok: true };
                }
                await peer.pc.addIceCandidate(init);
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        setAudioMuted(muted) {
            try {
                this.audioMuted = !!muted;
                if (this.localStream) {
                    this.localStream.getAudioTracks().forEach((t) => {
                        t.enabled = !this.audioMuted;
                    });
                }
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async setVideoEnabled(enabled) {
            try {
                const wantEnabled = !!enabled;
                this.videoEnabled = wantEnabled;

                const liveVideoTracks = this.localStream
                    ? this.localStream
                          .getVideoTracks()
                          .filter((t) => t.readyState === 'live')
                    : [];

                if (liveVideoTracks.length > 0) {
                    liveVideoTracks.forEach((t) => {
                        t.enabled = wantEnabled;
                    });
                    this._refreshLocalElement();
                    return { ok: true };
                }

                if (!wantEnabled) {
                    return { ok: true };
                }

                // Mid-call upgrade from audio-only to video.
                if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
                    return {
                        ok: false,
                        error: 'Camera capture is not supported in this environment.',
                    };
                }
                const epoch = this.teardownEpoch;
                const videoStream = await navigator.mediaDevices.getUserMedia({
                    video: {
                        width: { ideal: 1280 },
                        height: { ideal: 720 },
                        frameRate: { ideal: 30 },
                    },
                    audio: false,
                });
                if (this.teardownEpoch !== epoch) {
                    videoStream.getTracks().forEach((t) => {
                        try {
                            t.stop();
                        } catch (_) {}
                    });
                    return { ok: false, error: 'Call torn down during camera capture.' };
                }
                const newTrack = videoStream.getVideoTracks()[0];
                if (!newTrack) {
                    return { ok: false, error: 'No video track returned by camera.' };
                }
                newTrack.enabled = true;
                if (!this.localStream) {
                    this.localStream = new MediaStream();
                }
                this.localStream.addTrack(newTrack);

                if (!this.screenStream) {
                    for (const [peerPubkey, peer] of this.peers.entries()) {
                        if (!peer.active) continue;
                        if (peer.videoSender) {
                            await peer.videoSender.replaceTrack(newTrack);
                        } else {
                            peer.videoSender = peer.pc.addTrack(
                                newTrack,
                                this.localStream
                            );
                            if (peer.pc.signalingState === 'stable') {
                                await this._triggerRenegotiation(
                                    peerPubkey,
                                    peer,
                                    false
                                );
                            }
                        }
                    }
                }
                this._refreshLocalElement();
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async setScreenShare(enabled) {
            try {
                const wantShare = !!enabled;
                if (wantShare) {
                    if (
                        !navigator.mediaDevices ||
                        typeof navigator.mediaDevices.getDisplayMedia !== 'function'
                    ) {
                        return {
                            ok: false,
                            error: 'Screen sharing is not supported in this browser or WebView.',
                        };
                    }

                    if (this.screenStream) {
                        this.screenStream.getTracks().forEach((t) => {
                            try {
                                t.stop();
                            } catch (_) {}
                        });
                        this.screenStream = null;
                    }

                    const epoch = this.teardownEpoch;
                    const displayStream = await navigator.mediaDevices.getDisplayMedia({
                        video: true,
                        audio: false,
                    });
                    if (this.teardownEpoch !== epoch) {
                        displayStream.getTracks().forEach((t) => {
                            try {
                                t.stop();
                            } catch (_) {}
                        });
                        return { ok: false, error: 'Call torn down during screen capture.' };
                    }
                    const screenTrack = displayStream.getVideoTracks()[0];
                    if (!screenTrack) {
                        displayStream.getTracks().forEach((t) => t.stop());
                        return {
                            ok: false,
                            error: 'Screen capture did not produce a video track.',
                        };
                    }

                    this.screenStream = displayStream;
                    screenTrack.onended = () => {
                        this.setScreenShare(false).catch(() => {});
                    };

                    for (const [peerPubkey, peer] of this.peers.entries()) {
                        if (!peer.active) continue;
                        if (peer.videoSender) {
                            await peer.videoSender.replaceTrack(screenTrack);
                        } else {
                            peer.videoSender = peer.pc.addTrack(
                                screenTrack,
                                displayStream
                            );
                            if (peer.pc.signalingState === 'stable') {
                                await this._triggerRenegotiation(
                                    peerPubkey,
                                    peer,
                                    false
                                );
                            }
                        }
                    }

                    this._refreshLocalElement();
                    return { ok: true, active: true };
                }

                // Disable screen sharing and restore camera track if present.
                const hadScreen = !!this.screenStream;
                if (this.screenStream) {
                    this.screenStream.getTracks().forEach((t) => {
                        try {
                            t.onended = null;
                            t.stop();
                        } catch (_) {}
                    });
                    this.screenStream = null;
                }

                const camTrack = this.localStream
                    ? this.localStream
                          .getVideoTracks()
                          .find((t) => t.readyState === 'live') || null
                    : null;
                if (camTrack) {
                    camTrack.enabled = this.videoEnabled;
                }

                for (const peer of this.peers.values()) {
                    if (!peer.active || !peer.videoSender) continue;
                    try {
                        await peer.videoSender.replaceTrack(
                            this.videoEnabled ? camTrack : null
                        );
                    } catch (_) {}
                }

                this._refreshLocalElement();
                if (hadScreen) {
                    this._pushEvent({
                        type: 'screen_share_state',
                        active: false,
                    });
                }
                return { ok: true, active: false };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async switchMediaDevice(kind, deviceId) {
            try {
                const normalizedKind = (kind || '').toLowerCase();
                if (normalizedKind === 'audiooutput') {
                    const supportsSinkId =
                        typeof HTMLMediaElement !== 'undefined' &&
                        typeof HTMLMediaElement.prototype.setSinkId === 'function';
                    if (!supportsSinkId) {
                        return {
                            ok: false,
                            error: 'Speaker selection (setSinkId) is not supported in this browser.',
                        };
                    }
                    this.audioOutputDeviceId = deviceId || null;
                    for (const elementId of this.peerBindings.values()) {
                        const el = document.getElementById(elementId);
                        if (el && typeof el.setSinkId === 'function') {
                            await el.setSinkId(this.audioOutputDeviceId || '');
                        }
                    }
                    return { ok: true };
                }

                if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
                    return {
                        ok: false,
                        error: 'Media device switching is not supported in this environment.',
                    };
                }

                const epoch = this.teardownEpoch;
                if (normalizedKind === 'audioinput' || normalizedKind === 'audio') {
                    const stream = await navigator.mediaDevices.getUserMedia({
                        audio: {
                            deviceId: deviceId ? { ideal: deviceId } : undefined,
                            echoCancellation: true,
                            noiseSuppression: true,
                            autoGainControl: true,
                        },
                        video: false,
                    });
                    if (this.teardownEpoch !== epoch) {
                        stream.getTracks().forEach((t) => {
                            try {
                                t.stop();
                            } catch (_) {}
                        });
                        return { ok: false, error: 'Call torn down during microphone switch.' };
                    }
                    const newTrack = stream.getAudioTracks()[0];
                    if (!newTrack) {
                        return { ok: false, error: 'Selected microphone returned no audio track.' };
                    }
                    newTrack.enabled = !this.audioMuted;

                    if (!this.localStream) {
                        this.localStream = new MediaStream();
                    }
                    this.localStream.getAudioTracks().forEach((old) => {
                        this.localStream.removeTrack(old);
                        try {
                            old.stop();
                        } catch (_) {}
                    });
                    this.localStream.addTrack(newTrack);

                    for (const [peerPubkey, peer] of this.peers.entries()) {
                        if (!peer.active) continue;
                        if (peer.audioSender) {
                            await peer.audioSender.replaceTrack(newTrack);
                        } else {
                            peer.audioSender = peer.pc.addTrack(
                                newTrack,
                                this.localStream
                            );
                            if (peer.pc.signalingState === 'stable') {
                                await this._triggerRenegotiation(
                                    peerPubkey,
                                    peer,
                                    false
                                );
                            }
                        }
                    }
                    return { ok: true };
                }

                if (normalizedKind === 'videoinput' || normalizedKind === 'video') {
                    const stream = await navigator.mediaDevices.getUserMedia({
                        video: {
                            deviceId: deviceId ? { ideal: deviceId } : undefined,
                            width: { ideal: 1280 },
                            height: { ideal: 720 },
                            frameRate: { ideal: 30 },
                        },
                        audio: false,
                    });
                    if (this.teardownEpoch !== epoch) {
                        stream.getTracks().forEach((t) => {
                            try {
                                t.stop();
                            } catch (_) {}
                        });
                        return { ok: false, error: 'Call torn down during camera switch.' };
                    }
                    const newTrack = stream.getVideoTracks()[0];
                    if (!newTrack) {
                        return { ok: false, error: 'Selected camera returned no video track.' };
                    }
                    newTrack.enabled = this.videoEnabled;

                    if (!this.localStream) {
                        this.localStream = new MediaStream();
                    }
                    this.localStream.getVideoTracks().forEach((old) => {
                        this.localStream.removeTrack(old);
                        try {
                            old.stop();
                        } catch (_) {}
                    });
                    this.localStream.addTrack(newTrack);

                    if (!this.screenStream) {
                        for (const [peerPubkey, peer] of this.peers.entries()) {
                            if (!peer.active) continue;
                            if (peer.videoSender) {
                                await peer.videoSender.replaceTrack(newTrack);
                            } else {
                                peer.videoSender = peer.pc.addTrack(
                                    newTrack,
                                    this.localStream
                                );
                                if (peer.pc.signalingState === 'stable') {
                                    await this._triggerRenegotiation(
                                        peerPubkey,
                                        peer,
                                        false
                                    );
                                }
                            }
                        }
                    }
                    this._refreshLocalElement();
                    return { ok: true };
                }

                return {
                    ok: false,
                    error: `Unsupported media device kind: ${kind}`,
                };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        async listMediaDevices() {
            try {
                if (
                    !navigator.mediaDevices ||
                    typeof navigator.mediaDevices.enumerateDevices !== 'function'
                ) {
                    return { ok: true, devices: [] };
                }
                const list = await navigator.mediaDevices.enumerateDevices();
                const supportsSinkId =
                    typeof HTMLMediaElement !== 'undefined' &&
                    typeof HTMLMediaElement.prototype.setSinkId === 'function';
                const devices = list
                    .filter((d) => supportsSinkId || d.kind !== 'audiooutput')
                    .map((d) => ({
                        device_id: d.deviceId || '',
                        kind: d.kind || '',
                        label: d.label || '',
                    }));
                return { ok: true, devices };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        attachMediaElements(localElementId, peerBindings) {
            try {
                if (typeof localElementId === 'string' && localElementId.length > 0) {
                    this.localElementId = localElementId;
                    this._refreshLocalElement();
                }

                if (Array.isArray(peerBindings)) {
                    for (const binding of peerBindings) {
                        let peerPubkey = null;
                        let elementId = null;
                        if (Array.isArray(binding) && binding.length >= 2) {
                            peerPubkey = binding[0];
                            elementId = binding[1];
                        } else if (binding && typeof binding === 'object') {
                            peerPubkey = binding.peer_pubkey;
                            elementId = binding.element_id;
                        }
                        if (
                            typeof peerPubkey === 'string' &&
                            peerPubkey.length > 0 &&
                            typeof elementId === 'string' &&
                            elementId.length > 0
                        ) {
                            this.peerBindings.set(peerPubkey, elementId);
                            this._refreshPeerElement(peerPubkey);
                        }
                    }
                }
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        drainEvents() {
            const drained = this.pendingEvents;
            this.pendingEvents = [];
            return drained;
        }

        closePeer(peerPubkey) {
            try {
                const peer = this.peers.get(peerPubkey);
                if (peer) {
                    this._disposePeerEntry(peerPubkey, peer);
                } else {
                    this.earlyCandidates.delete(peerPubkey);
                }
                this.peerBindings.delete(peerPubkey);
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }

        teardownAll() {
            try {
                this.teardownEpoch += 1;
                this.mediaRequestId += 1;
                for (const [peerPubkey, peer] of Array.from(this.peers.entries())) {
                    this._disposePeerEntry(peerPubkey, peer);
                }
                this.peers.clear();
                this.earlyCandidates.clear();

                if (this.screenStream) {
                    this.screenStream.getTracks().forEach((t) => {
                        try {
                            t.onended = null;
                            t.stop();
                        } catch (_) {}
                    });
                    this.screenStream = null;
                }

                if (this.localStream) {
                    this.localStream.getTracks().forEach((t) => {
                        try {
                            t.stop();
                        } catch (_) {}
                    });
                    this.localStream = null;
                }

                if (this.localElementId) {
                    const localEl = document.getElementById(this.localElementId);
                    if (localEl) {
                        try {
                            localEl.srcObject = null;
                        } catch (_) {}
                    }
                    this.localElementId = null;
                }

                for (const elementId of this.peerBindings.values()) {
                    const el = document.getElementById(elementId);
                    if (el) {
                        try {
                            el.srcObject = null;
                        } catch (_) {}
                    }
                }
                this.peerBindings.clear();
                this.pendingEvents = [];
                this.audioMuted = false;
                this.videoEnabled = false;
                this.audioOutputDeviceId = null;
                return { ok: true };
            } catch (err) {
                return { ok: false, error: formatError(err) };
            }
        }
    }

    window.__nostrBlueWebRtc = new NostrBlueWebRtcController();
})();
