// Simple voice recorder implementation
// Handles all MediaRecorder complexity in JavaScript

class VoiceRecorderManager {
    constructor() {
        this.recorders = new Map();
        this.cancelledIds = new Set();
        this.generations = new Map();
    }

    async startRecording(recorderId) {
        let stream = null;
        try {
            // Clean up any existing recorder with this ID first
            if (this.recorders.has(recorderId)) {
                this.cleanup(recorderId);
            }
            this.cancelledIds.delete(recorderId);
            const gen = (this.generations.get(recorderId) || 0) + 1;
            this.generations.set(recorderId, gen);

            // Request microphone access
            stream = await navigator.mediaDevices.getUserMedia({ audio: true });

            // If cleanup() or a newer startRecording() ran while getUserMedia was pending, release tracks immediately.
            if (this.cancelledIds.has(recorderId) || this.generations.get(recorderId) !== gen) {
                stream.getTracks().forEach(track => track.stop());
                return { success: false, error: 'Recording cancelled' };
            }

            // Try MIME types in order of preference
            const mimeTypes = [
                'audio/webm;codecs=opus',
                'audio/webm',
                'audio/mp4',
                'audio/ogg;codecs=opus'
            ];

            let selectedMime = 'audio/webm'; // fallback
            for (const mime of mimeTypes) {
                if (MediaRecorder.isTypeSupported(mime)) {
                    selectedMime = mime;
                    console.log('[VoiceRecorder] Selected MIME type:', selectedMime);
                    break;
                }
            }

            // Create MediaRecorder with timeslice for regular data chunks
            const recorder = new MediaRecorder(stream, { mimeType: selectedMime });
            const chunks = [];
            const startTime = Date.now();
            const entry = { recorder, stream, chunks, startTime, gen, cancelled: false };

            recorder.ondataavailable = (e) => {
                if (!entry.cancelled && e.data && e.data.size > 0) {
                    chunks.push(e.data);
                    console.log('[VoiceRecorder] Chunk recorded:', e.data.size, 'bytes, total chunks:', chunks.length);
                }
            };

            recorder.onstop = async () => {
                // Always stop microphone tracks first.
                stream.getTracks().forEach(track => track.stop());

                if (
                    entry.cancelled
                    || this.cancelledIds.has(recorderId)
                    || this.generations.get(recorderId) !== gen
                ) {
                    return;
                }

                console.log('[VoiceRecorder] Recording stopped, total chunks:', chunks.length);

                const duration = (Date.now() - startTime) / 1000;
                const blob = new Blob(chunks, { type: selectedMime });

                // Convert blob to array buffer for Rust
                const arrayBuffer = await blob.arrayBuffer();
                const bytes = new Uint8Array(arrayBuffer);

                // Extract waveform
                const waveform = await this.extractWaveform(blob);

                if (
                    entry.cancelled
                    || this.cancelledIds.has(recorderId)
                    || this.generations.get(recorderId) !== gen
                ) {
                    return;
                }

                // Store result
                const result = {
                    bytes: bytes,
                    duration: duration,
                    waveform: waveform,
                    mimeType: selectedMime,
                    success: true
                };

                this.recorders.set(recorderId, { result, stream, recorder: null, gen, cancelled: false });

                console.log('[VoiceRecorder] Recording ready:', duration.toFixed(2) + 's', 'size:', bytes.length, 'bytes');
            };

            recorder.onerror = (e) => {
                console.error('[VoiceRecorder] Error:', e);
                stream.getTracks().forEach(track => track.stop());
                if (
                    !entry.cancelled
                    && !this.cancelledIds.has(recorderId)
                    && this.generations.get(recorderId) === gen
                ) {
                    this.recorders.set(recorderId, {
                        result: { success: false, error: e.message || 'Recording error' },
                        stream,
                        recorder: null,
                        gen,
                        cancelled: false
                    });
                }
            };

            // Start recording with 1 second timeslice
            recorder.start(1000);

            this.recorders.set(recorderId, entry);

            console.log('[VoiceRecorder] Started recording with ID:', recorderId);
            return { success: true };

        } catch (error) {
            if (stream) {
                stream.getTracks().forEach(track => track.stop());
            }
            console.error('[VoiceRecorder] Failed to start:', error);
            return { success: false, error: error.message };
        }
    }

    stopRecording(recorderId) {
        const data = this.recorders.get(recorderId);
        if (!data) {
            console.warn('[VoiceRecorder] No recorder found for ID:', recorderId);
            return { success: false, error: 'Recorder not found' };
        }

        if (data.recorder && data.recorder.state !== 'inactive') {
            console.log('[VoiceRecorder] Stopping recorder:', recorderId);
            data.recorder.stop();
        }

        return { success: true };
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
        const data = this.recorders.get(recorderId);
        if (data) {
            data.cancelled = true;
            if (data.stream) {
                data.stream.getTracks().forEach(track => track.stop());
            }
            if (data.recorder && data.recorder.state !== 'inactive') {
                try { data.recorder.stop(); } catch (_) {}
            }
        }
        this.recorders.delete(recorderId);
        console.log('[VoiceRecorder] Cleaned up recorder:', recorderId);
    }

    async extractWaveform(blob) {
        try {
            const arrayBuffer = await blob.arrayBuffer();
            const audioContext = new (window.OfflineAudioContext || window.webkitOfflineAudioContext)(1, 1, 44100);
            const audioBuffer = await audioContext.decodeAudioData(arrayBuffer);

            const samples = audioBuffer.getChannelData(0);
            const numBuckets = 100;
            const bucketSize = Math.floor(samples.length / numBuckets);

            const waveform = [];

            for (let i = 0; i < numBuckets; i++) {
                const start = i * bucketSize;
                const end = Math.min(start + bucketSize, samples.length);

                let sumSquares = 0;
                for (let j = start; j < end; j++) {
                    sumSquares += samples[j] * samples[j];
                }
                const rms = Math.sqrt(sumSquares / (end - start));
                const normalized = Math.min(100, Math.floor(rms * 200));
                waveform.push(normalized);
            }

            console.log('[VoiceRecorder] Extracted waveform, peak:', Math.max(...waveform));
            return waveform;
        } catch (err) {
            console.warn('[VoiceRecorder] Failed to extract waveform:', err.message);
            return Array(100).fill(0);
        }
    }
}

// Global instance
window.voiceRecorderManager = new VoiceRecorderManager();
