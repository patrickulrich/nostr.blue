// Cross-platform voice recorder + client-side WSOLA Voice Privacy Anonymizer.
// Works across Web WASM, Desktop WebKitGTK, and Android WebView via JSON-safe APIs.

class VoiceRecorderManager {
    constructor() {
        this.recorders = new Map();
        this.cancelledIds = new Set();
        this.generations = new Map();
        this.presetGenerations = new Map();
    }

    _pruneTrackingMaps() {
        const MAX_TRACKED = 128;
        while (this.cancelledIds.size > MAX_TRACKED) {
            const oldest = this.cancelledIds.values().next().value;
            this.cancelledIds.delete(oldest);
        }
        for (const map of [this.generations, this.presetGenerations]) {
            if (map.size > MAX_TRACKED) {
                for (const key of map.keys()) {
                    if (map.size <= MAX_TRACKED) break;
                    if (!this.recorders.has(key)) {
                        map.delete(key);
                    }
                }
            }
        }
    }

    async startRecording(recorderId) {
        let stream = null;
        let audioCtx = null;
        try {
            if (this.recorders.has(recorderId)) {
                this.cleanup(recorderId);
            }
            this.cancelledIds.delete(recorderId);
            const gen = (this.generations.get(recorderId) || 0) + 1;
            this.generations.set(recorderId, gen);

            if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
                return { success: false, error: 'Microphone recording is not supported in this browser or WebView.' };
            }

            stream = await navigator.mediaDevices.getUserMedia({
                audio: {
                    echoCancellation: true,
                    noiseSuppression: true,
                    autoGainControl: true,
                }
            });

            if (this.cancelledIds.has(recorderId) || this.generations.get(recorderId) !== gen) {
                stream.getTracks().forEach(track => track.stop());
                return { success: false, error: 'Recording cancelled' };
            }

            // Live AnalyserNode for real 30fps microphone waveform visualization.
            let analyser = null;
            let analyserData = null;
            try {
                const AudioCtx = window.AudioContext || window.webkitAudioContext;
                if (AudioCtx) {
                    audioCtx = new AudioCtx();
                    const source = audioCtx.createMediaStreamSource(stream);
                    analyser = audioCtx.createAnalyser();
                    analyser.fftSize = 256;
                    analyser.smoothingTimeConstant = 0.65;
                    source.connect(analyser);
                    analyserData = new Uint8Array(analyser.frequencyBinCount);
                }
            } catch (_) {
                audioCtx = null;
                analyser = null;
            }

            const mimeTypes = [
                'audio/webm;codecs=opus',
                'audio/webm',
                'audio/mp4',
                'audio/ogg;codecs=opus'
            ];

            let selectedMime = '';
            if (typeof MediaRecorder !== 'undefined' && typeof MediaRecorder.isTypeSupported === 'function') {
                for (const mime of mimeTypes) {
                    if (MediaRecorder.isTypeSupported(mime)) {
                        selectedMime = mime;
                        break;
                    }
                }
            }

            const recorder = selectedMime
                ? new MediaRecorder(stream, { mimeType: selectedMime })
                : new MediaRecorder(stream);
            const actualMime = recorder.mimeType || selectedMime || 'audio/webm';
            const chunks = [];
            const startTime = Date.now();
            const entry = {
                recorder,
                stream,
                audioCtx,
                analyser,
                analyserData,
                chunks,
                startTime,
                gen,
                cancelled: false,
                previewUrl: null,
                result: null,
            };

            recorder.ondataavailable = (e) => {
                if (!entry.cancelled && e.data && e.data.size > 0) {
                    chunks.push(e.data);
                }
            };

            recorder.onstop = async () => {
                stream.getTracks().forEach(track => track.stop());
                if (audioCtx) {
                    try { await audioCtx.close(); } catch (_) {}
                }

                if (
                    entry.cancelled
                    || this.cancelledIds.has(recorderId)
                    || this.generations.get(recorderId) !== gen
                ) {
                    return;
                }

                const wallDuration = Math.max(0.1, (Date.now() - startTime) / 1000);
                const blob = new Blob(chunks, { type: actualMime });
                const arrayBuffer = await blob.arrayBuffer();
                const bytes = new Uint8Array(arrayBuffer);

                let decodedBuffer = null;
                let duration = wallDuration;
                let waveform = Array(100).fill(18);
                try {
                    const OfflineCtx = window.OfflineAudioContext || window.webkitOfflineAudioContext;
                    const decodeCtx = new OfflineCtx(1, 1, 24000);
                    decodedBuffer = await decodeCtx.decodeAudioData(arrayBuffer.slice(0));
                    if (decodedBuffer && isFinite(decodedBuffer.duration) && decodedBuffer.duration > 0) {
                        duration = decodedBuffer.duration;
                    }
                    waveform = this.extractWaveformFromSamples(decodedBuffer.getChannelData(0), 100);
                } catch (err) {
                    console.warn('[VoiceRecorder] Waveform decode fallback:', err && err.message);
                }

                if (
                    entry.cancelled
                    || this.cancelledIds.has(recorderId)
                    || this.generations.get(recorderId) !== gen
                ) {
                    return;
                }

                const previewUrl = URL.createObjectURL(blob);
                const result = {
                    success: true,
                    preset: 'original',
                    duration,
                    // Original capture (restored immediately when switching back to 'original')
                    originalBytes: bytes,
                    originalMimeType: actualMime,
                    originalWaveform: waveform,
                    originalBuffer: decodedBuffer,
                    // Currently active output (original or WSOLA-anonymized)
                    bytes,
                    mimeType: actualMime,
                    waveform,
                    previewUrl,
                };

                this.recorders.set(recorderId, {
                    result,
                    stream: null,
                    recorder: null,
                    audioCtx: null,
                    analyser: null,
                    analyserData: null,
                    gen,
                    cancelled: false,
                    previewUrl,
                });
            };

            recorder.onerror = (e) => {
                stream.getTracks().forEach(track => track.stop());
                if (audioCtx) {
                    try { audioCtx.close(); } catch (_) {}
                }
                if (
                    !entry.cancelled
                    && !this.cancelledIds.has(recorderId)
                    && this.generations.get(recorderId) === gen
                ) {
                    this.recorders.set(recorderId, {
                        result: { success: false, error: (e && e.message) || 'Recording error' },
                        stream: null,
                        recorder: null,
                        gen,
                        cancelled: false,
                        previewUrl: null,
                    });
                }
            };

            recorder.start(250);
            this.recorders.set(recorderId, entry);
            return { success: true };
        } catch (error) {
            if (stream) {
                stream.getTracks().forEach(track => track.stop());
            }
            if (audioCtx) {
                try { await audioCtx.close(); } catch (_) {}
            }
            return { success: false, error: (error && error.message) || String(error) };
        }
    }

    stopRecording(recorderId) {
        const data = this.recorders.get(recorderId);
        if (!data) {
            return { success: false, error: 'Recorder not found' };
        }
        if (data.recorder && data.recorder.state !== 'inactive') {
            data.recorder.stop();
        }
        return { success: true };
    }

    getLiveLevels(recorderId, barCount = 32) {
        const data = this.recorders.get(recorderId);
        if (!data || !data.analyser || !data.analyserData) {
            return null;
        }
        data.analyser.getByteFrequencyData(data.analyserData);
        const src = data.analyserData;
        const usable = Math.max(barCount, Math.floor(src.length * 0.65));
        const step = usable / barCount;
        const out = [];
        for (let i = 0; i < barCount; i++) {
            const start = Math.floor(i * step);
            const end = Math.max(start + 1, Math.floor((i + 1) * step));
            let peak = 0;
            for (let j = start; j < end && j < src.length; j++) {
                if (src[j] > peak) peak = src[j];
            }
            out.push(Math.min(100, Math.max(10, Math.round((peak / 255) * 100))));
        }
        return out;
    }

    getStatus(recorderId) {
        const data = this.recorders.get(recorderId);
        if (!data || !data.result) {
            return { ready: false };
        }
        const r = data.result;
        if (!r.success) {
            return { ready: true, success: false, error: r.error || 'Recording failed' };
        }
        return {
            ready: true,
            success: true,
            duration: r.duration,
            waveform: r.waveform,
            mimeType: r.mimeType,
            preset: r.preset || 'original',
            sizeBytes: r.bytes ? r.bytes.length : 0,
            previewUrl: r.previewUrl || '',
        };
    }

    /**
     * Client-side WSOLA pitch-shift + formant EQ Voice Privacy Anonymizer.
     * Presets: 'original' | 'deep' | 'high' | 'neutral'
     */
    async applyPreset(recorderId, preset) {
        const data = this.recorders.get(recorderId);
        if (!data || !data.result || !data.result.success) {
            return { success: false, error: 'No completed recording available' };
        }
        const r = data.result;
        const normalizedPreset = ['original', 'deep', 'high', 'neutral'].includes(preset)
            ? preset
            : 'original';

        if (normalizedPreset === r.preset) {
            return this.getStatus(recorderId);
        }

        const startGen = data.gen;
        const presetGen = (this.presetGenerations.get(recorderId) || 0) + 1;
        this.presetGenerations.set(recorderId, presetGen);
        const isStale = () =>
            data.cancelled
            || this.cancelledIds.has(recorderId)
            || this.generations.get(recorderId) !== startGen
            || this.presetGenerations.get(recorderId) !== presetGen
            || this.recorders.get(recorderId) !== data;

        if (normalizedPreset === 'original') {
            if (isStale()) {
                return { success: false, error: 'Recording cancelled' };
            }
            this._swapPreviewUrl(data, r, r.originalBytes, r.originalMimeType);
            r.bytes = r.originalBytes;
            r.mimeType = r.originalMimeType;
            r.waveform = r.originalWaveform;
            r.preset = 'original';
            return this.getStatus(recorderId);
        }

        try {
            // Decode original buffer lazily if initial decode failed
            let srcBuf = r.originalBuffer;
            if (!srcBuf) {
                const OfflineCtx = window.OfflineAudioContext || window.webkitOfflineAudioContext;
                const decodeCtx = new OfflineCtx(1, 1, 24000);
                srcBuf = await decodeCtx.decodeAudioData(r.originalBytes.buffer.slice(0));
                if (isStale()) {
                    return { success: false, error: 'Recording cancelled' };
                }
                r.originalBuffer = srcBuf;
            }

            // Downmix & resample to 16 kHz mono for fast, deterministic offline WSOLA + compact WAV
            const targetRate = 16000;
            const monoInput = await this._resampleToMono(srcBuf, targetRate);
            if (isStale()) {
                return { success: false, error: 'Recording cancelled' };
            }

            const cfg = {
                deep:    { pitch: 0.78, lowShelfDb: 5.5, highShelfDb: -3.5, peakFreq: 420,  peakDb: 2.5, jitter: 0.008 },
                high:    { pitch: 1.25, lowShelfDb: -4.5, highShelfDb: 4.5, peakFreq: 2100, peakDb: 3.0, jitter: 0.008 },
                neutral: { pitch: 0.90, lowShelfDb: -2.0, highShelfDb: 1.5, peakFreq: 1150, peakDb: -4.0, jitter: 0.015 },
            }[normalizedPreset];

            // Step 1: WSOLA time-scale by pitch factor (preserves natural pitch harmonics while stretching)
            // Step 2: Resample back to original length -> pure pitch shift at original speaking tempo!
            const stretched = this._wsolaTimeScale(monoInput, cfg.pitch, targetRate);
            const shifted = this._linearResample(stretched, monoInput.length, cfg.jitter);

            // Step 3: Formant-shaping EQ via OfflineAudioContext (disguises vocal tract resonance)
            const shapedBuffer = await this._applyFormantEq(shifted, targetRate, cfg);
            if (isStale()) {
                return { success: false, error: 'Recording cancelled' };
            }
            const shaped = shapedBuffer.getChannelData(0);

            // Step 4: Re-encode anonymized AudioBuffer to compact Opus/WebM (or MP4) via
            // AudioContext.createMediaStreamDestination() + MediaRecorder, with automatic
            // 16 kHz mono WAV fallback when MediaRecorder / stream capture is unavailable.
            const newWaveform = this.extractWaveformFromSamples(shaped, 100);
            let encodedBytes = null;
            let encodedMime = 'audio/wav';
            const compressed = await this._reencodeBufferToCompressed(shapedBuffer, isStale);
            if (isStale()) {
                return { success: false, error: 'Recording cancelled' };
            }
            if (compressed && compressed.bytes && compressed.bytes.length > 0) {
                encodedBytes = compressed.bytes;
                encodedMime = compressed.mimeType;
            } else {
                encodedBytes = this._encodeMonoWav16(shaped, targetRate);
                encodedMime = 'audio/wav';
            }

            if (isStale()) {
                return { success: false, error: 'Recording cancelled' };
            }
            this._swapPreviewUrl(data, r, encodedBytes, encodedMime);
            r.bytes = encodedBytes;
            r.mimeType = encodedMime;
            r.waveform = newWaveform;
            r.preset = normalizedPreset;
            return this.getStatus(recorderId);
        } catch (err) {
            console.error('[VoiceRecorder] Anonymizer failed:', err);
            return { success: false, error: (err && err.message) || 'Voice anonymization failed' };
        }
    }

    _swapPreviewUrl(data, result, bytes, mimeType) {
        if (result.previewUrl) {
            try { URL.revokeObjectURL(result.previewUrl); } catch (_) {}
        }
        const blob = new Blob([bytes], { type: mimeType });
        const url = URL.createObjectURL(blob);
        result.previewUrl = url;
        data.previewUrl = url;
    }

    async _resampleToMono(audioBuffer, targetRate) {
        const length = Math.max(1, Math.round(audioBuffer.duration * targetRate));
        const OfflineCtx = window.OfflineAudioContext || window.webkitOfflineAudioContext;
        const ctx = new OfflineCtx(1, length, targetRate);
        const src = ctx.createBufferSource();
        src.buffer = audioBuffer;
        src.connect(ctx.destination);
        src.start(0);
        const rendered = await ctx.startRendering();
        return rendered.getChannelData(0);
    }

    /**
     * WSOLA (Waveform Similarity Overlap-Add) time-scale modification.
     * `stretch > 1` lengthens the signal; `stretch < 1` shortens it.
     */
    _wsolaTimeScale(input, stretch, sampleRate) {
        const n = input.length;
        if (n < 1024 || Math.abs(stretch - 1.0) < 0.005) {
            return new Float32Array(input);
        }
        const winSize = Math.round(sampleRate * 0.045); // 45 ms Hann window (~720 samples @ 16kHz)
        const halfWin = Math.floor(winSize / 2);
        const synthHop = halfWin;
        const analysisHop = Math.max(16, Math.round(synthHop / stretch));
        const maxSearch = Math.min(Math.floor(halfWin * 0.6), 192);
        const outLen = Math.max(winSize, Math.round(n * stretch));
        const out = new Float32Array(outLen);
        const norm = new Float32Array(outLen);

        // Precompute Hann window
        const hann = new Float32Array(winSize);
        for (let i = 0; i < winSize; i++) {
            hann[i] = 0.5 * (1 - Math.cos((2 * Math.PI * i) / (winSize - 1)));
        }

        // Copy first frame
        for (let i = 0; i < winSize && i < n && i < outLen; i++) {
            out[i] += input[i] * hann[i];
            norm[i] += hann[i];
        }

        let outPos = synthHop;
        let inNominal = analysisHop;
        let prevInPos = 0;

        while (outPos + winSize <= outLen && inNominal + winSize < n) {
            // Natural continuation reference segment starting at prevInPos + synthHop
            const natStart = prevInPos + synthHop;
            let bestOffset = 0;
            if (natStart + halfWin < n) {
                let bestCorr = -Infinity;
                const lo = Math.max(-maxSearch, -inNominal);
                const hi = Math.min(maxSearch, n - winSize - inNominal);
                for (let delta = lo; delta <= hi; delta += 2) {
                    const cand = inNominal + delta;
                    let corr = 0;
                    let energyA = 1e-9;
                    let energyB = 1e-9;
                    for (let k = 0; k < halfWin; k += 2) {
                        const a = input[natStart + k];
                        const b = input[cand + k];
                        corr += a * b;
                        energyA += a * a;
                        energyB += b * b;
                    }
                    const score = corr / Math.sqrt(energyA * energyB);
                    if (score > bestCorr) {
                        bestCorr = score;
                        bestOffset = delta;
                    }
                }
            }

            const chosenIn = Math.max(0, Math.min(n - winSize, inNominal + bestOffset));
            for (let i = 0; i < winSize; i++) {
                const w = hann[i];
                out[outPos + i] += input[chosenIn + i] * w;
                norm[outPos + i] += w;
            }
            prevInPos = chosenIn;
            outPos += synthHop;
            inNominal += analysisHop;
        }

        for (let i = 0; i < outLen; i++) {
            if (norm[i] > 1e-4) {
                out[i] /= norm[i];
            }
        }
        return out;
    }

    _linearResample(input, targetLen, jitterAmount = 0) {
        const out = new Float32Array(targetLen);
        const maxIdx = input.length - 1;
        if (maxIdx <= 0) return out;
        const baseStep = maxIdx / Math.max(1, targetLen - 1);
        for (let i = 0; i < targetLen; i++) {
            // Subtle slow sinusoidal pitch micro-modulation to disrupt static spectral fingerprinting
            const mod = jitterAmount > 0
                ? Math.sin((i / targetLen) * Math.PI * 6.0) * jitterAmount * 22.0
                : 0;
            const pos = Math.max(0, Math.min(maxIdx, i * baseStep + mod));
            const idx = Math.floor(pos);
            const frac = pos - idx;
            const s0 = input[idx];
            const s1 = input[Math.min(maxIdx, idx + 1)];
            out[i] = s0 + (s1 - s0) * frac;
        }
        return out;
    }

    async _applyFormantEq(samples, sampleRate, cfg) {
        const OfflineCtx = window.OfflineAudioContext || window.webkitOfflineAudioContext;
        const ctx = new OfflineCtx(1, samples.length, sampleRate);
        const buf = ctx.createBuffer(1, samples.length, sampleRate);
        buf.copyToChannel(samples, 0);

        const src = ctx.createBufferSource();
        src.buffer = buf;

        const hp = ctx.createBiquadFilter();
        hp.type = 'highpass';
        hp.frequency.value = 90;

        const lowShelf = ctx.createBiquadFilter();
        lowShelf.type = 'lowshelf';
        lowShelf.frequency.value = 280;
        lowShelf.gain.value = cfg.lowShelfDb;

        const peak = ctx.createBiquadFilter();
        peak.type = 'peaking';
        peak.frequency.value = cfg.peakFreq;
        peak.Q.value = 1.4;
        peak.gain.value = cfg.peakDb;

        const highShelf = ctx.createBiquadFilter();
        highShelf.type = 'highshelf';
        highShelf.frequency.value = 2600;
        highShelf.gain.value = cfg.highShelfDb;

        const comp = ctx.createDynamicsCompressor();
        comp.threshold.value = -14;
        comp.ratio.value = 3;

        src.connect(hp);
        hp.connect(lowShelf);
        lowShelf.connect(peak);
        peak.connect(highShelf);
        highShelf.connect(comp);
        comp.connect(ctx.destination);

        src.start(0);
        return await ctx.startRendering();
    }

    /**
     * Re-encode a rendered `AudioBuffer` into compact Opus/WebM (or MP4/Opus-Ogg)
     * using `AudioContext.createMediaStreamDestination()` + `MediaRecorder`.
     * Returns `{ bytes, mimeType }` on success, or `null` to trigger WAV fallback
     * on browsers/WebViews lacking `MediaRecorder` or stream capture support.
     */
    async _reencodeBufferToCompressed(audioBuffer, isStale) {
        const AudioCtx = window.AudioContext || window.webkitAudioContext;
        if (!AudioCtx || typeof MediaRecorder === 'undefined') {
            return null;
        }
        const preferredMimes = [
            'audio/webm;codecs=opus',
            'audio/webm',
            'audio/mp4',
            'audio/ogg;codecs=opus',
        ];
        let selectedMime = '';
        if (typeof MediaRecorder.isTypeSupported === 'function') {
            for (const mime of preferredMimes) {
                try {
                    if (MediaRecorder.isTypeSupported(mime)) {
                        selectedMime = mime;
                        break;
                    }
                } catch (_) {}
            }
        }
        if (!selectedMime) {
            return null;
        }

        let ctx = null;
        let dest = null;
        let src = null;
        let recorder = null;
        let staleTimer = null;
        let tailTimer = null;
        let watchdogTimer = null;

        const cleanup = () => {
            if (staleTimer) { clearInterval(staleTimer); staleTimer = null; }
            if (tailTimer) { clearTimeout(tailTimer); tailTimer = null; }
            if (watchdogTimer) { clearTimeout(watchdogTimer); watchdogTimer = null; }
            if (src) {
                try { src.onended = null; src.stop(); } catch (_) {}
                try { src.disconnect(); } catch (_) {}
                src = null;
            }
            if (dest && dest.stream) {
                try { dest.stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
            }
            if (ctx) {
                try { ctx.close().catch(() => {}); } catch (_) {}
                ctx = null;
            }
        };

        try {
            ctx = new AudioCtx();
            if (typeof ctx.createMediaStreamDestination !== 'function') {
                cleanup();
                return null;
            }
            if (ctx.state === 'suspended') {
                await ctx.resume().catch(() => {});
            }
            if (ctx.state !== 'running' || (isStale && isStale())) {
                cleanup();
                return null;
            }

            dest = ctx.createMediaStreamDestination();
            const playBuf = ctx.createBuffer(
                audioBuffer.numberOfChannels,
                audioBuffer.length,
                audioBuffer.sampleRate
            );
            for (let ch = 0; ch < audioBuffer.numberOfChannels; ch++) {
                playBuf.copyToChannel(audioBuffer.getChannelData(ch), ch);
            }
            src = ctx.createBufferSource();
            src.buffer = playBuf;
            src.connect(dest);

            try {
                recorder = new MediaRecorder(dest.stream, {
                    mimeType: selectedMime,
                    audioBitsPerSecond: 32000,
                });
            } catch (_) {
                recorder = new MediaRecorder(dest.stream, { mimeType: selectedMime });
            }
            const actualMime = recorder.mimeType || selectedMime;
            const chunks = [];

            const encoded = await new Promise((resolve) => {
                let finished = false;
                const finish = (val) => {
                    if (finished) return;
                    finished = true;
                    cleanup();
                    resolve(val);
                };

                recorder.ondataavailable = (ev) => {
                    if (ev.data && ev.data.size > 0) {
                        chunks.push(ev.data);
                    }
                };
                recorder.onerror = () => finish(null);
                recorder.onstop = async () => {
                    if (isStale && isStale()) {
                        finish(null);
                        return;
                    }
                    try {
                        const blob = new Blob(chunks, { type: actualMime });
                        if (blob.size === 0) {
                            finish(null);
                            return;
                        }
                        const bytes = new Uint8Array(await blob.arrayBuffer());
                        finish({ bytes, mimeType: actualMime });
                    } catch (_) {
                        finish(null);
                    }
                };

                const stopRecorder = () => {
                    if (recorder && recorder.state !== 'inactive') {
                        try { recorder.stop(); } catch (_) { finish(null); }
                    } else {
                        finish(null);
                    }
                };

                src.onended = () => {
                    // Brief tail lets the Opus packetizer flush final buffered frames.
                    tailTimer = setTimeout(stopRecorder, 100);
                };

                staleTimer = setInterval(() => {
                    if (isStale && isStale()) {
                        stopRecorder();
                    }
                }, 150);

                const maxWaitMs = Math.ceil(audioBuffer.duration * 1000) + 3000;
                watchdogTimer = setTimeout(stopRecorder, maxWaitMs);

                recorder.start(100);
                src.start(0);
            });

            return encoded;
        } catch (err) {
            console.warn('[VoiceRecorder] Opus/WebM re-encode unavailable, falling back to WAV:', err);
            cleanup();
            return null;
        }
    }

    _encodeMonoWav16(samples, sampleRate) {
        const numSamples = samples.length;
        const buffer = new ArrayBuffer(44 + numSamples * 2);
        const view = new DataView(buffer);
        const writeStr = (offset, s) => {
            for (let i = 0; i < s.length; i++) view.setUint8(offset + i, s.charCodeAt(i));
        };
        writeStr(0, 'RIFF');
        view.setUint32(4, 36 + numSamples * 2, true);
        writeStr(8, 'WAVE');
        writeStr(12, 'fmt ');
        view.setUint32(16, 16, true);           // PCM chunk size
        view.setUint16(20, 1, true);            // PCM format
        view.setUint16(22, 1, true);            // Mono
        view.setUint32(24, sampleRate, true);
        view.setUint32(28, sampleRate * 2, true);
        view.setUint16(32, 2, true);
        view.setUint16(34, 16, true);
        writeStr(36, 'data');
        view.setUint32(40, numSamples * 2, true);
        let offset = 44;
        for (let i = 0; i < numSamples; i++) {
            const s = Math.max(-1, Math.min(1, samples[i]));
            view.setInt16(offset, s < 0 ? s * 0x8000 : s * 0x7fff, true);
            offset += 2;
        }
        return new Uint8Array(buffer);
    }

    getResultBase64(recorderId) {
        const data = this.recorders.get(recorderId);
        if (!data || !data.result || !data.result.success || !data.result.bytes) {
            return { success: false, error: 'Recording not ready' };
        }
        const r = data.result;
        const bytes = r.bytes;
        const chunkSize = 0x8000;
        let binary = '';
        for (let i = 0; i < bytes.length; i += chunkSize) {
            const slice = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
            binary += String.fromCharCode.apply(null, slice);
        }
        return {
            success: true,
            base64: btoa(binary),
            duration: r.duration,
            waveform: r.waveform,
            mimeType: r.mimeType,
            preset: r.preset || 'original',
        };
    }

    getResult(recorderId) {
        const data = this.recorders.get(recorderId);
        if (!data || !data.result) {
            return null;
        }
        return data.result;
    }

    cleanup(recorderId) {
        this.cancelledIds.add(recorderId);
        this.presetGenerations.set(recorderId, (this.presetGenerations.get(recorderId) || 0) + 1);
        const data = this.recorders.get(recorderId);
        if (data) {
            data.cancelled = true;
            if (data.stream) {
                data.stream.getTracks().forEach(track => track.stop());
            }
            if (data.audioCtx) {
                try { data.audioCtx.close(); } catch (_) {}
            }
            if (data.recorder && data.recorder.state !== 'inactive') {
                try { data.recorder.stop(); } catch (_) {}
            }
            if (data.previewUrl) {
                try { URL.revokeObjectURL(data.previewUrl); } catch (_) {}
            }
            if (data.result && data.result.previewUrl && data.result.previewUrl !== data.previewUrl) {
                try { URL.revokeObjectURL(data.result.previewUrl); } catch (_) {}
            }
        }
        this.recorders.delete(recorderId);
        this._pruneTrackingMaps();
    }

    extractWaveformFromSamples(samples, numBuckets = 100) {
        if (!samples || samples.length === 0) {
            return Array(numBuckets).fill(15);
        }
        const bucketSize = Math.max(1, Math.floor(samples.length / numBuckets));
        const waveform = [];
        for (let i = 0; i < numBuckets; i++) {
            const start = i * bucketSize;
            const end = Math.min(start + bucketSize, samples.length);
            let sumSquares = 0;
            for (let j = start; j < end; j++) {
                sumSquares += samples[j] * samples[j];
            }
            const rms = Math.sqrt(sumSquares / Math.max(1, end - start));
            waveform.push(Math.min(100, Math.floor(rms * 240)));
        }
        return waveform;
    }
}

window.voiceRecorderManager = new VoiceRecorderManager();
