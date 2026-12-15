use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use tokio::sync::{mpsc, oneshot};

use super::ConnectionState;

const SAMPLE_RATE: u32 = 48000;
const OPUS_FRAME_SIZE: usize = 960;
const MAX_DECODE_SAMPLES: usize = 5760;
/// Playback latency cap, in samples (0.5 s at 48 kHz): audio buffered
/// beyond this is dropped from the front by the output callback.
const RING_BUFFER_MAX_SAMPLES: usize = 24000;
/// `start_publishing` without a MoQ track to publish into.
const NO_TRACK_ERROR: &str = "No track available";
/// Duration of one Opus frame (960 samples @ 48 kHz) in microseconds.
const FRAME_DURATION_US: u64 = 20_000;
/// Number of consecutive Opus frames packed into a single moq-lite group
/// (= one QUIC uni-stream). The first frame in a group opens the stream;
/// `finish()` FINs it.
///
/// **Production value = 50** (≈ 1 s of audio per group → 1 stream/sec).
/// The nostrnests production relay's per-subscriber forward pipeline
/// sustains ≈ 40 streams/sec; at one frame per group (50 streams/sec) it
/// stops forwarding to a subscriber entirely after 6–14 s of sustained
/// speech. Two-phone field tests on the same relay additionally showed
/// smaller batches (5/10) hitting a separate listener-side cliff after
/// ~13-16 s, while 50 has headroom; the reference listener's production
/// build ships 50. Its cross-stack interop harness against a local
/// `moq-relay 0.10.25` needed ≤5 — a regime this app does not target by
/// default. Trade-off: a late
/// joiner waits ≤ 1 group boundary (1 s) for their first frame, and a
/// stream RST loses ≤ 1 s of audio.
const FRAMES_PER_GROUP: usize = 50;

/// Encode a value as an RFC 9000 §16 QUIC varint (2-bit length prefix:
/// `<64`→1B, `<2^14`→2B, `<2^30`→4B, else 8B).
///
/// Nests audio frames use this as the `timestamp_us` container prefix —
/// the kixelated/moq `hang` "legacy" container layout is
/// `varint(timestamp_us) ++ raw_opus_packet` per frame
/// (`rs/hang/src/container/frame.rs`). Every speaker in the ecosystem
/// (nostr.blue web among them) emits it; listeners (including
/// WebCodecs-based web watchers, which schedule playback off the
/// timestamp) depend on it being present.
fn encode_quic_varint(v: u64) -> Vec<u8> {
    if v < 64 {
        vec![v as u8]
    } else if v < (1 << 14) {
        vec![0x40 | (v >> 8) as u8, v as u8]
    } else if v < (1 << 30) {
        vec![
            0x80 | (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
        ]
    } else {
        vec![
            0xC0 | (v >> 56) as u8,
            (v >> 48) as u8,
            (v >> 40) as u8,
            (v >> 32) as u8,
            (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
        ]
    }
}

/// Strip the leading RFC 9000 §16 varint from a nest audio frame, returning
/// the bare Opus payload, following the reference listener's
/// legacy-prefix stripper: the varint length is
/// encoded in the top 2 bits of the first byte (`00`→1, `01`→2, `10`→4,
/// `11`→8 bytes). Returns the frame unchanged when the varint header would
/// overrun the payload (malformed frame — surface upstream rather than
/// silently mask).
fn strip_quic_varint_prefix(frame: &[u8]) -> &[u8] {
    if frame.is_empty() {
        return frame;
    }
    let tag = (frame[0] >> 6) & 0x3;
    let varint_len = 1usize << tag;
    if frame.len() < varint_len {
        return frame;
    }
    &frame[varint_len..]
}

/// Both-attempts-failed error from [`decode_with_fallback`]: records why
/// each wire interpretation was rejected so the drop warning says which
/// one (or both) failed.
#[derive(Debug)]
struct FrameDecodeError {
    /// Decoding the varint-stripped payload (the conforming
    /// `varint(ts) ++ opus_packet` wire format) failed with this.
    stripped: opus::Error,
    /// Decoding the raw frame bytes (bare-Opus publisher fallback) failed
    /// with this; `None` when the retry was skipped because nothing was
    /// stripped (the bare interpretation is byte-identical to the first
    /// attempt).
    bare: Option<opus::Error>,
}

impl std::fmt::Display for FrameDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.bare {
            Some(bare) => {
                write!(f, "stripped: {stripped}, bare: {bare}", stripped = self.stripped)
            }
            None => write!(f, "unstripped: {}", self.stripped),
        }
    }
}

/// Decode one received nest-audio frame, tolerating both wire formats seen
/// in the wild: the conforming `varint(timestamp_us) ++ opus_packet`
/// layout (every current speaker) and bare Opus packets published by
/// older nostr.blue desktop builds — whose TOC byte the varint stripper
/// eats, corrupting the stripped interpretation.
///
/// The stripped payload is tried first (the success path is unchanged);
/// only on its error is the ORIGINAL frame decoded as a fallback.
/// libopus rejects invalid packets without advancing decoder state, so
/// the double attempt in one iteration is state-safe. The frame is
/// dropped only when both interpretations fail.
fn decode_with_fallback(
    decoder: &mut opus::Decoder,
    frame: &[u8],
    output: &mut [f32],
) -> Result<usize, FrameDecodeError> {
    let stripped = strip_quic_varint_prefix(frame);
    match decoder.decode_float(stripped, output, false) {
        Ok(len) => Ok(len),
        // Nothing was stripped: the "bare" retry would decode the exact
        // same bytes — don't attempt it twice.
        Err(stripped_err) if stripped.len() == frame.len() => Err(FrameDecodeError {
            stripped: stripped_err,
            bare: None,
        }),
        Err(stripped_err) => match decoder.decode_float(frame, output, false) {
            Ok(len) => Ok(len),
            Err(bare_err) => Err(FrameDecodeError {
                stripped: stripped_err,
                bare: Some(bare_err),
            }),
        },
    }
}

/// Pure group-pacing decision used by the encoding thread: tracks how many
/// frames have been written to the currently-open moq-lite group and reports
/// when the group is full and must be FIN'd. Extracted so the batching
/// behavior is unit-testable without cpal/moq.
#[derive(Debug, Default)]
struct GroupPacer {
    frames_in_group: usize,
}

impl GroupPacer {
    /// Record one written frame; returns `true` when the group just reached
    /// [`FRAMES_PER_GROUP`] and must be finished.
    fn on_frame_written(&mut self) -> bool {
        self.frames_in_group += 1;
        if self.frames_in_group >= FRAMES_PER_GROUP {
            self.frames_in_group = 0;
            true
        } else {
            false
        }
    }

    /// Reset after an out-of-band group close (mute edge, publisher swap).
    fn reset(&mut self) {
        self.frames_in_group = 0;
    }
}

/// Whether the native engine may open the microphone right now. Pure, so
/// the mute rule is unit-testable without cpal.
///
/// The rule is fail-closed: the input device is never opened while muted —
/// a muted speaker does not merely drop the frames, the microphone is not
/// touched at all — and it is opened only for an armed publisher (`StartPublishing`
/// was accepted), at most once. A speaker who starts muted gets their input
/// stream from the first unmute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MicDecision {
    OpenInput,
    KeepClosed,
}

fn decide_open_input(is_muted: bool, armed: bool, input_stream_open: bool) -> MicDecision {
    if is_muted || !armed || input_stream_open {
        MicDecision::KeepClosed
    } else {
        MicDecision::OpenInput
    }
}

/// What `do_start_publishing` does before touching the capture device.
/// Pure, so the ordering is unit-testable without cpal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishStart {
    /// Not connected to a track: an error, and the microphone stays closed.
    MissingTrack,
    /// Armed with a track, but muted: the first unmute opens the input.
    KeepMicClosed,
    /// Open the input and start encoding.
    OpenInput,
}

/// The track is checked FIRST: without one there is nothing to publish into,
/// and the capture device must never be opened to find that out.
fn decide_publish_start(has_track: bool, is_muted: bool, armed: bool) -> PublishStart {
    if !has_track {
        PublishStart::MissingTrack
    } else {
        match decide_open_input(is_muted, armed, /*input_stream_open=*/ false) {
            MicDecision::KeepClosed => PublishStart::KeepMicClosed,
            MicDecision::OpenInput => PublishStart::OpenInput,
        }
    }
}

/// Store `value` under `key`, handing the entry it displaces to
/// `on_displaced` (which is never called for an absent key).
fn replace_entry<T>(
    map: &mut HashMap<String, T>,
    key: &str,
    value: T,
    on_displaced: impl FnOnce(T),
) {
    if let Some(previous) = map.insert(key.to_string(), value) {
        on_displaced(previous);
    }
}

/// Lock-free single-producer / single-consumer FIFO of samples between the
/// decode task (producer) and the cpal output callback (consumer).
///
/// The callback runs on the audio thread, where it may not block, allocate
/// or take a lock — the previous `Mutex<VecDeque>` was contended with the
/// decode task, which held the lock across its own `drain`. Storage is
/// allocated once; [`push_slice`](Self::push_slice) and
/// [`drain_into`](Self::drain_into) only move two atomic indices.
///
/// Soundness of the `unsafe impl Sync` below rests on the SPSC contract:
///
/// * exactly one producer thread stores `tail` and writes slots; exactly one
///   consumer thread stores `head` and reads slots;
/// * the producer writes slot `tail & mask` only after observing (Acquire on
///   `head`) that the slot was consumed, and publishes `tail` (Release) only
///   after the data is written;
/// * the consumer reads slot `head & mask` only after observing (Acquire on
///   `tail`) that it was written, and publishes `head` (Release) only after
///   the data is read.
struct SpscSampleRing {
    slots: UnsafeCell<Box<[f32]>>,
    /// `capacity - 1`; the capacity is a power of two.
    mask: usize,
    /// Index of the oldest sample not yet read (consumer-owned).
    head: AtomicUsize,
    /// Index one past the newest written sample (producer-owned).
    tail: AtomicUsize,
}

unsafe impl Sync for SpscSampleRing {}

impl SpscSampleRing {
    /// A ring holding at least `min_samples` samples (rounded up to a power
    /// of two so the index wrap is a mask).
    fn with_capacity_samples(min_samples: usize) -> Self {
        let capacity = min_samples.max(2).next_power_of_two();
        Self {
            slots: UnsafeCell::new(vec![0.0; capacity].into_boxed_slice()),
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Samples written but not yet read: exact for the consumer, a lower
    /// bound for the producer (it may not have seen the latest `head`).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.tail
            .load(Ordering::Relaxed)
            .wrapping_sub(self.head.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    fn is_full(&self) -> bool {
        self.len() >= self.capacity()
    }

    /// Producer: append `samples`, returning how many were accepted. Samples
    /// beyond the free space are dropped — never blocks, never allocates.
    fn push_slice(&self, samples: &[f32]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        // Pairs with the consumer's `head` Release store.
        let head = self.head.load(Ordering::Acquire);
        let free = self.capacity() - tail.wrapping_sub(head);
        let accepted = samples.len().min(free);
        let slots = unsafe { &mut *self.slots.get() };
        for (i, &sample) in samples.iter().take(accepted).enumerate() {
            slots[tail.wrapping_add(i) & self.mask] = sample;
        }
        // Publishes the writes above to the consumer.
        self.tail
            .store(tail.wrapping_add(accepted), Ordering::Release);
        accepted
    }

    /// Consumer: discard the oldest samples until at most `max_buffered`
    /// remain, then fill `out` with what is left (zero-filling any
    /// shortfall). Returns how many samples of `out` came from the ring.
    ///
    /// The cap keeps playback from drifting behind live audio when the
    /// speaker's capture clock runs faster than this device's playback
    /// clock. Only the consumer may advance `head`, so the cap lives here
    /// rather than where the old buffer applied it (the producer's
    /// post-`extend` drain).
    fn drain_into(&self, out: &mut [f32], max_buffered: usize) -> usize {
        let mut head = self.head.load(Ordering::Relaxed);
        // Pairs with the producer's `tail` Release store.
        let tail = self.tail.load(Ordering::Acquire);
        let excess = tail.wrapping_sub(head).saturating_sub(max_buffered);
        if excess > 0 {
            head = head.wrapping_add(excess);
            // Frees the skipped slots for the producer.
            self.head.store(head, Ordering::Release);
        }
        let available = tail.wrapping_sub(head).min(out.len());
        let slots = unsafe { &*self.slots.get() };
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = if i < available {
                slots[head.wrapping_add(i) & self.mask]
            } else {
                0.0
            };
        }
        self.head
            .store(head.wrapping_add(available), Ordering::Release);
        available
    }
}

enum NativeCmd {
    Connect {
        relay_url: String,
        namespace: String,
        jwt: String,
        /// Local user's hex pubkey. Used as the MoQ broadcast path so other
        /// clients can subscribe to `{my_pubkey}/audio/data`. Verified wire
        /// contract at `@moq/publish/src/audio/encoder.ts:31`
        /// (`Audio.Encoder.TRACK = "audio/data"`), matching the ecosystem
        /// MoQ track layout.
        my_pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    StartPublishing {
        reply: oneshot::Sender<Result<(), String>>,
    },
    StopPublishing {
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetMuted {
        muted: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SubscribeToParticipant {
        pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    UnsubscribeFromParticipant {
        pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Disconnect {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

struct SharedState {
    connection: ConnectionState,
    tracks: Vec<String>,
    /// Peak mic level (0.0–1.0) from the most recent encode frame. Updated
    /// by the encoding thread in `do_start_publishing`; read by
    /// `get_mic_level` for Phase 1.5 energy-gated speaking detection.
    /// Shared via Arc so the encoding thread can update it without locking
    /// `SharedState`'s mutex on every audio frame.
    last_mic_level: Arc<AtomicU32>,
    /// Phase 3.7: per-participant peak audio level (0.0–1.0), keyed by hex
    /// pubkey. Updated by each subscriber's decode task; read by
    /// `get_all_participant_levels` for remote speaking detection.
    participant_levels: Arc<StdMutex<HashMap<String, f32>>>,
    /// Per-participant playback gain (0.0–2.0, default 1.0), keyed by hex
    /// pubkey. Set by `set_participant_volume` and read by each subscriber's
    /// decode task before pushing samples into the playback ring.
    participant_volumes: Arc<StdMutex<HashMap<String, f32>>>,
}

#[derive(Clone)]
pub struct NativeBridge {
    cmd_tx: mpsc::UnboundedSender<NativeCmd>,
    shared: Arc<StdMutex<SharedState>>,
}

impl NativeBridge {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let mic_level = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let participant_levels = Arc::new(StdMutex::new(HashMap::new()));
        let participant_volumes = Arc::new(StdMutex::new(HashMap::new()));
        let shared = Arc::new(StdMutex::new(SharedState {
            connection: ConnectionState::Disconnected,
            tracks: Vec::new(),
            last_mic_level: mic_level.clone(),
            participant_levels: participant_levels.clone(),
            participant_volumes: participant_volumes.clone(),
        }));
        let shared_clone = shared.clone();
        // The microphone starts muted. This flag outlives individual
        // publish sessions on the bridge, so a session that begins without
        // an explicit unmute (a speaker promotion, a session recycle) must
        // never inherit an open mic from whatever came before.
        let is_muted = Arc::new(AtomicBool::new(true));
        let is_muted_clone = is_muted.clone();
        let encoding_shutdown = Arc::new(AtomicBool::new(false));
        let encoding_shutdown_clone = encoding_shutdown.clone();
        let mic_level_clone = mic_level.clone();
        let participant_levels_clone = participant_levels.clone();
        let participant_volumes_clone = participant_volumes.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    log::error!("Failed to create audio runtime: {}", e);
                    return;
                }
            };
            rt.block_on(async move {
                let mut engine = Engine {
                    cmd_rx,
                    shared: shared_clone,
                    moq_session: None,
                    origin: None,
                    broadcast: None,
                    track: None,
                    input_stream: None,
                    subscribers: HashMap::new(),
                    is_muted: is_muted_clone,
                    encoding_shutdown: encoding_shutdown_clone,
                    mic_level: mic_level_clone,
                    participant_levels: participant_levels_clone,
                    participant_volumes: participant_volumes_clone,
                    publishing_armed: false,
                };
                engine.run().await;
            });
        });
        NativeBridge { cmd_tx, shared }
    }

    pub async fn connect(
        &self,
        relay_url: &str,
        namespace: &str,
        jwt: &str,
        my_pubkey: &str,
    ) -> Result<(), String> {
        self.set_state(ConnectionState::Connecting);
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::Connect {
                relay_url: relay_url.to_string(),
                namespace: namespace.to_string(),
                jwt: jwt.to_string(),
                my_pubkey: my_pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        self.set_state(ConnectionState::Connected);
        Ok(())
    }

    pub async fn start_publishing(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::StartPublishing { reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    pub async fn stop_publishing(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::StopPublishing { reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    pub async fn set_muted(&self, muted: bool) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::SetMuted { muted, reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    pub async fn subscribe(&self, pubkey: &str) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::SubscribeToParticipant {
                pubkey: pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !s.tracks.contains(&pubkey.to_string()) {
            s.tracks.push(pubkey.to_string());
        }
        Ok(())
    }

    pub async fn unsubscribe(&self, pubkey: &str) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::UnsubscribeFromParticipant {
                pubkey: pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.tracks.retain(|t| t != pubkey);
        Ok(())
    }

    pub async fn disconnect(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::Disconnect { reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        self.set_state(ConnectionState::Disconnected);
        Ok(())
    }

    pub fn connection_state(&self) -> ConnectionState {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).connection.clone()
    }

    pub fn participant_tracks(&self) -> Vec<String> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).tracks.clone()
    }

    /// Read the most recent mic level (0.0–1.0). Phase 1.5 energy-gated
    /// speaking detection polls this every 100ms.
    pub fn get_mic_level(&self) -> f32 {
        f32::from_bits(
            self.shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_mic_level
                .load(Ordering::Relaxed),
        )
    }

    /// Phase 3.7: Read all per-participant peak levels as a `{pubkey: level}`
    /// map. Remote speaking detection polls this every 100ms.
    pub fn get_all_participant_levels(&self) -> HashMap<String, f32> {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let levels = shared.participant_levels.lock().unwrap_or_else(|e| e.into_inner());
        levels.clone()
    }

    /// Set playback gain (0.0–2.0) for a single remote speaker.
    pub fn set_participant_volume(&self, pubkey: &str, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let mut volumes = shared
            .participant_volumes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        volumes.insert(pubkey.to_string(), clamped);
    }

    fn set_state(&self, state: ConnectionState) {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).connection = state;
    }
}

impl Default for NativeBridge {
    fn default() -> Self {
        Self::new()
    }
}

struct Engine {
    cmd_rx: mpsc::UnboundedReceiver<NativeCmd>,
    shared: Arc<StdMutex<SharedState>>,
    moq_session: Option<moq_lite::Session>,
    origin: Option<moq_lite::OriginProducer>,
    broadcast: Option<moq_lite::BroadcastProducer>,
    track: Option<moq_lite::TrackProducer>,
    input_stream: Option<cpal::Stream>,
    subscribers: HashMap<String, SubState>,
    is_muted: Arc<AtomicBool>,
    encoding_shutdown: Arc<AtomicBool>,
    /// `StartPublishing` was accepted and nothing has stopped it since.
    /// Together with `is_muted` this decides whether a mute toggle may open
    /// the input device (see [`decide_open_input`]).
    publishing_armed: bool,
    /// Shared with the encoding thread and `SharedState.last_mic_level`.
    /// Updated per-frame with the peak amplitude of the PCM input.
    /// Stores `f32::to_bits()` in an `AtomicU32` (std has no `AtomicF32`).
    mic_level: Arc<AtomicU32>,
    /// Phase 3.7: per-participant peak levels, shared between decode tasks
    /// and `SharedState.participant_levels`. Each decode task locks only
    /// this map (never `shared`), mirroring the `ring_buf_dec` pattern.
    participant_levels: Arc<StdMutex<HashMap<String, f32>>>,
    /// Per-participant playback gain map shared with decode tasks.
    participant_volumes: Arc<StdMutex<HashMap<String, f32>>>,
}

struct SubState {
    _output_stream: cpal::Stream,
    _decode_task: tokio::task::AbortHandle,
}

impl SubState {
    /// Stop this subscription's decode task; the output stream closes when
    /// `self` drops. An `AbortHandle` does nothing when merely dropped, so
    /// every retirement path has to call this.
    fn abort(self) {
        self._decode_task.abort();
    }
}

/// Track `new` as the subscription for `pubkey`, aborting the one it
/// replaces. A re-subscribe used to overwrite the entry alone, which left
/// the previous decode task (and its output stream) running until the
/// remote track ended.
fn replace_subscriber(subscribers: &mut HashMap<String, SubState>, pubkey: &str, new: SubState) {
    replace_entry(subscribers, pubkey, new, SubState::abort);
}

impl Engine {
    async fn run(&mut self) {
        while let Some(cmd) = self.cmd_rx.recv().await {
            self.handle_cmd(cmd).await;
        }
    }

    async fn handle_cmd(&mut self, cmd: NativeCmd) {
        match cmd {
            NativeCmd::Connect {
                relay_url,
                namespace,
                jwt,
                my_pubkey,
                reply,
            } => {
                let _ = reply.send(self.do_connect(&relay_url, &namespace, &jwt, &my_pubkey).await);
            }
            NativeCmd::StartPublishing { reply } => {
                self.publishing_armed = true;
                let _ = reply.send(self.do_start_publishing());
            }
            NativeCmd::StopPublishing { reply } => {
                self.publishing_armed = false;
                self.encoding_shutdown.store(true, Ordering::Relaxed);
                self.input_stream = None;
                let _ = reply.send(Ok(()));
            }
            NativeCmd::SetMuted { muted, reply } => {
                self.is_muted.store(muted, Ordering::Relaxed);
                // Unmuting an armed publisher that started muted opens the
                // input stream here; everything else leaves the device alone.
                let result =
                    match decide_open_input(muted, self.publishing_armed, self.input_stream.is_some())
                    {
                        MicDecision::OpenInput => match self.open_input_stream() {
                            Ok(()) => Ok(()),
                            Err(e) => {
                                // The microphone could not be opened: stay
                                // muted so the flag never claims an open
                                // microphone that does not exist.
                                self.is_muted.store(true, Ordering::Relaxed);
                                Err(e)
                            }
                        },
                        MicDecision::KeepClosed => Ok(()),
                    };
                let _ = reply.send(result);
            }
            NativeCmd::SubscribeToParticipant { pubkey, reply } => {
                let _ = reply.send(self.do_subscribe(&pubkey).await);
            }
            NativeCmd::UnsubscribeFromParticipant { pubkey, reply } => {
                if let Some(sub) = self.subscribers.remove(&pubkey) {
                    sub._decode_task.abort();
                }
                // Phase 3.7: remove level tracking AFTER abort to avoid
                // re-insert race from the not-yet-cancelled decode loop.
                if let Ok(mut map) = self.participant_levels.lock() {
                    map.remove(&pubkey);
                }
                let _ = reply.send(Ok(()));
            }
            NativeCmd::Disconnect { reply } => {
                self.do_disconnect();
                let _ = reply.send(Ok(()));
            }
        }
    }

    async fn do_connect(
        &mut self,
        relay_url: &str,
        namespace: &str,
        jwt: &str,
        my_pubkey: &str,
    ) -> Result<(), String> {
        let mut url = url::Url::parse(relay_url).map_err(|e| format!("Invalid URL: {}", e))?;

        // The MoQ convention puts the namespace in the
        // URL path: `https://moq.nostrnests.com:4443/nests/30312:<pk>:<d>?jwt=...`
        // The moq-rs relay uses the path to scope the session's announce root.
        if !namespace.is_empty() {
            let path = format!("/{}", namespace);
            url.set_path(&path);
        }

        if !jwt.is_empty() {
            url.query_pairs_mut().append_pair("jwt", jwt);
        }

        let wt_client = web_transport_quinn::ClientBuilder::new()
            .with_system_roots()
            .map_err(|e| format!("TLS config failed: {}", e))?;

        let wt_session = wt_client
            .connect(url)
            .await
            .map_err(|e| format!("WebTransport connect failed: {}", e))?;

        let origin = moq_lite::Origin::random();
        let origin_producer = origin.produce();

        let client = moq_lite::Client::new().with_origin(origin_producer.clone());
        let session = client
            .connect(wt_session)
            .await
            .map_err(|e| format!("MoQ connect failed: {}", e))?;

        let broadcast = moq_lite::Broadcast::new();
        let mut broadcast_producer = broadcast.produce();
        // Track name is the literal `"audio/data"` — verified at
        // `@moq/publish/src/audio/encoder.ts:31` (`Audio.Encoder.TRACK`).
        // The web path (`moq-nest.js`) already uses this name; this fix makes
        // desktop and web wire-compatible with each other and with the
        // reference impl.
        let track = broadcast_producer
            .create_track(moq_lite::Track::new("audio/data"))
            .map_err(|e| format!("Create track failed: {}", e))?;

        // Broadcast path is the local user's hex pubkey — other clients
        // subscribe via `consume({pubkey})` then `subscribe_track("audio/data")`.
        // (Ecosystem MoQ track layout.)
        // (Prior code published under `namespace`, which was wire-incompatible
        // with the web backend.)
        origin_producer.publish_broadcast(my_pubkey, broadcast_producer.consume());

        self.moq_session = Some(session);
        self.origin = Some(origin_producer);
        self.broadcast = Some(broadcast_producer);
        self.track = Some(track);

        Ok(())
    }

    fn do_start_publishing(&mut self) -> Result<(), String> {
        match decide_publish_start(
            self.track.is_some(),
            self.is_muted.load(Ordering::Relaxed),
            self.publishing_armed,
        ) {
            // Decided before the device is touched: without a track there
            // is nothing to publish into, and the microphone must not open.
            PublishStart::MissingTrack => Err(NO_TRACK_ERROR.to_string()),
            // A (re)start always builds a fresh stream, so an existing one
            // does not count as open here. While muted the microphone stays
            // closed: the first unmute (`SetMuted`) opens it.
            PublishStart::KeepMicClosed => {
                log::info!("Nests: publishing armed muted; the microphone stays closed until unmute");
                Ok(())
            }
            PublishStart::OpenInput => self.open_input_stream(),
        }
    }

    /// Open the capture device and spawn the encoding thread. Only reached
    /// through [`decide_open_input`] — never while muted.
    fn open_input_stream(&mut self) -> Result<(), String> {
        let result = self.open_input_stream_inner();
        if result.is_err() {
            // Never leave a capture stream open without its encoding thread.
            self.encoding_shutdown.store(true, Ordering::Relaxed);
            self.input_stream = None;
        }
        result
    }

    fn open_input_stream_inner(&mut self) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        // Before the capture device is touched: the encoding thread needs a
        // track to publish into, and the unmute path (`SetMuted`) reaches
        // this function without going through `do_start_publishing`.
        let track = self
            .track
            .clone()
            .ok_or_else(|| NO_TRACK_ERROR.to_string())?;

        self.encoding_shutdown.store(false, Ordering::Relaxed);

        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "No input device available".to_string())?;

        let (audio_tx, audio_rx) = std::sync::mpsc::channel::<Vec<f32>>();

        let stream_config = cpal::StreamConfig {
            channels: 1,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Default,
        };

        let err_fn = |err: cpal::StreamError| {
            log::error!("Audio input error: {}", err);
        };

        let stream = device
            .build_input_stream(
                &stream_config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    // Always forward real samples: the encoding thread owns
                    // the mute gate (drop frames + advance the timestamp
                    // clock), so a muted window appears on the wire as a real
                    // wall-clock gap and unmute stays sample-accurate.
                    let _ = audio_tx.send(data.to_vec());
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Build input stream failed: {}", e))?;

        stream
            .play()
            .map_err(|e| format!("Play input stream failed: {}", e))?;

        self.input_stream = Some(stream);

        let encoding_shutdown = self.encoding_shutdown.clone();
        let mic_level = self.mic_level.clone();
        let is_muted = self.is_muted.clone();
        std::thread::spawn(move || {
            let mut encoder = match opus::Encoder::new(
                SAMPLE_RATE,
                opus::Channels::Mono,
                opus::Application::Audio,
            ) {
                Ok(e) => e,
                Err(e) => {
                    log::error!("Opus encoder init failed: {}", e);
                    return;
                }
            };
            let mut pcm_buffer = Vec::with_capacity(OPUS_FRAME_SIZE * 2);
            let mut output = vec![0u8; 4000];
            let mut track = track;
            // Frame-index-derived timestamp clock (NOT wall clock): each
            // captured PCM frame occupies exactly one FRAME_DURATION_US slot
            // in the timeline, and the counter advances on EVERY frame —
            // including encoder failures and muted frames — so a mute gap
            // shows up on the wire as a real wall-clock gap (timestamps jump
            // forward by the muted duration) rather than collapsing the
            // silence. A send-time wall clock would drift forward of the
            // actual capture time whenever `write_frame` blocks on transport
            // backpressure, and WebCodecs listeners schedule playback off
            // this value (a monotonically increasing frame index).
            let mut frame_index: u64 = 0;
            // Mute-edge latch: FIN the open group exactly once per
            // unmuted→muted transition so listeners see a clean group
            // boundary instead of a half-delivered group that never
            // completes (web watchers render a "stalled"
            // indicator on the latter).
            let mut was_muted = false;
            // Batched group state: FRAMES_PER_GROUP consecutive frames share
            // one moq-lite group (one QUIC uni-stream). `append_group()`
            // opens the stream; `finish()` FINs it.
            let mut current_group: Option<moq_lite::GroupProducer> = None;
            let mut pacer = GroupPacer::default();
            while let Ok(samples) = audio_rx.recv() {
                if encoding_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                pcm_buffer.extend_from_slice(&samples);
                let mut read_pos = 0;
                while pcm_buffer.len() - read_pos >= OPUS_FRAME_SIZE {
                    let frame = &pcm_buffer[read_pos..read_pos + OPUS_FRAME_SIZE];
                    let timestamp_us = frame_index * FRAME_DURATION_US;
                    frame_index += 1;
                    read_pos += OPUS_FRAME_SIZE;
                    if is_muted.load(Ordering::Relaxed) {
                        // EGG-03 rule 8: mute = stop publishing. No silence
                        // frames; the mic stays open, the timestamp clock
                        // keeps advancing, and the group gets a clean FIN so
                        // listeners don't sit on a half-delivered group.
                        if !was_muted {
                            was_muted = true;
                            if let Some(mut g) = current_group.take() {
                                let _ = g.finish();
                            }
                            pacer.reset();
                        }
                        mic_level.store(0.0f32.to_bits(), Ordering::Relaxed);
                        continue;
                    }
                    was_muted = false;
                    // Peak amplitude for speaking detection (Phase 1.5) —
                    // computed from the raw PCM frame before encoding.
                    let peak = frame
                        .iter()
                        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
                    mic_level.store(peak.to_bits(), Ordering::Relaxed);
                    let encoded = match encoder.encode_float(frame, &mut output) {
                        Ok(len) => &output[..len],
                        Err(e) => {
                            log::warn!("Opus encode error: {}", e);
                            continue;
                        }
                    };
                    // hang "legacy" container frame:
                    // varint(timestamp_us) ++ opus packet.
                    let ts = encode_quic_varint(timestamp_us);
                    let mut payload = Vec::with_capacity(ts.len() + encoded.len());
                    payload.extend_from_slice(&ts);
                    payload.extend_from_slice(encoded);
                    if current_group.is_none() {
                        match track.append_group() {
                            Ok(g) => current_group = Some(g),
                            Err(e) => {
                                log::warn!(
                                    "Group open failed: {}, stopping encoding",
                                    e
                                );
                                return;
                            }
                        }
                    }
                    let write_result = current_group
                        .as_mut()
                        .map_or(Ok(()), |g| g.write_frame(payload));
                    if let Err(e) = write_result {
                        log::warn!("Track write failed: {}, stopping encoding", e);
                        if let Some(mut g) = current_group.take() {
                            let _ = g.finish();
                        }
                        return;
                    }
                    if pacer.on_frame_written()
                        && let Some(mut g) = current_group.take() {
                            let _ = g.finish();
                        }
                }
                if read_pos > 0 {
                    pcm_buffer.drain(..read_pos);
                }
            }
            // Channel closed (StopPublishing dropped the input stream) — FIN
            // the open group so listeners aren't left on a half-delivered
            // group, then clear the level.
            if let Some(mut g) = current_group.take() {
                let _ = g.finish();
            }
            // Clear the level when encoding stops.
            mic_level.store(0.0f32.to_bits(), Ordering::Relaxed);
        });

        Ok(())
    }

    async fn do_subscribe(&mut self, pubkey: &str) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let origin = self.origin.as_ref().ok_or("Not connected")?;
        // Broadcast path is the speaker's hex pubkey (no `/audio` suffix —
        // that was the old wrong convention; this matches the ecosystem
        // MoQ track layout.)
        let broadcast_consumer = origin
            .consume()
            .get_broadcast(pubkey)
            .ok_or("Broadcast not found")?;

        // Track name is the literal `"audio/data"` — verified at
        // `@moq/publish/src/audio/encoder.ts:31`.
        let track_consumer = broadcast_consumer
            .subscribe_track(&moq_lite::Track::new("audio/data"))
            .map_err(|e| format!("Subscribe failed: {}", e))?;

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No output device".to_string())?;

        let stream_config = cpal::StreamConfig {
            channels: 1,
            sample_rate: cpal::SampleRate(SAMPLE_RATE),
            buffer_size: cpal::BufferSize::Default,
        };

        // Playback buffer: the decode task produces into it, the cpal output
        // callback consumes from it. Lock-free, so the audio thread never
        // waits on the decoder (which used to hold the shared mutex across
        // its own drain).
        let ring_buf: Arc<SpscSampleRing> =
            Arc::new(SpscSampleRing::with_capacity_samples(RING_BUFFER_MAX_SAMPLES));

        let err_fn = |err: cpal::StreamError| {
            log::error!("Audio output error: {}", err);
        };

        let ring_buf_out = ring_buf.clone();
        let output_stream = device
            .build_output_stream(
                &stream_config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    // Real-time context: no lock, no allocation. Applies the
                    // latency cap, then fills from what is buffered (silence
                    // for any shortfall).
                    ring_buf_out.drain_into(data, RING_BUFFER_MAX_SAMPLES);
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Build output stream failed: {}", e))?;

        output_stream
            .play()
            .map_err(|e| format!("Play output failed: {}", e))?;

        let ring_buf_dec = ring_buf.clone();
        // Phase 3.7: clone participant_levels + volumes + pubkey for the decode task.
        let levels_map = self.participant_levels.clone();
        let volumes_map = self.participant_volumes.clone();
        let pubkey_for_level = pubkey.to_string();
        let decode_task = tokio::spawn(async move {
            let mut decoder = match opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono) {
                Ok(d) => d,
                Err(e) => {
                    log::error!("Opus decoder init failed: {}", e);
                    return;
                }
            };
            let mut track = track_consumer;
            let mut output = vec![0f32; MAX_DECODE_SAMPLES];
            loop {
                match track.read_frame().await {
                    Ok(Some(frame)) => {
                        // Decode with a bare-Opus fallback: conforming
                        // speakers send `varint(timestamp_us) ++
                        // opus_packet` (nostr.blue web among them — the
                        // reference listener's legacy-prefix stripper
                        // expects it),
                        // but old nostr.blue desktop builds published bare
                        // Opus packets, whose TOC byte the stripper eats.
                        // (Desktop playback is ring-buffer based, so the
                        // timestamp value itself is not needed here — only
                        // the prefix must go.)
                        match decode_with_fallback(&mut decoder, &frame, &mut output) {
                            Ok(len) => {
                                // Phase 3.7: compute peak amplitude for remote
                                // speaking detection (matches the local mic
                                // level computation in do_start_publishing).
                                let peak = output[..len]
                                    .iter()
                                    .fold(0.0f32, |acc, &s| acc.max(s.abs()));
                                if let Ok(mut map) = levels_map.lock() {
                                    map.insert(pubkey_for_level.clone(), peak);
                                }
                                let gain = volumes_map
                                    .lock()
                                    .ok()
                                    .and_then(|m| m.get(&pubkey_for_level).copied())
                                    .unwrap_or(1.0);
                                if (gain - 1.0).abs() > f32::EPSILON {
                                    for sample in &mut output[..len] {
                                        *sample = (*sample * gain).clamp(-1.0, 1.0);
                                    }
                                }
                                // Produced into the lock-free ring; the
                                // output callback drains it (and applies the
                                // latency cap) from the audio thread. Only a
                                // stalled consumer makes this drop samples.
                                let accepted = ring_buf_dec.push_slice(&output[..len]);
                                if accepted < len {
                                    log::debug!(
                                        "Nests: playback ring full, dropped {} samples",
                                        len - accepted
                                    );
                                }
                            }
                            Err(e) => {
                                log::warn!("Opus decode error: {}", e);
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("Track read error: {}", e);
                        break;
                    }
                }
            }
        });

        // A re-subscribe replaces the previous subscription AND aborts its
        // decode task: overwriting the entry alone left the old decode
        // loop running for the life of the remote track.
        replace_subscriber(
            &mut self.subscribers,
            pubkey,
            SubState {
                _output_stream: output_stream,
                _decode_task: decode_task.abort_handle(),
            },
        );

        Ok(())
    }

    fn do_disconnect(&mut self) {
        self.input_stream = None;
        self.publishing_armed = false;
        self.track = None;
        self.broadcast = None;
        for sub in self.subscribers.values() {
            sub._decode_task.abort();
        }
        self.subscribers.clear();
        // Phase 3.7: clear all per-participant levels and volume overrides.
        if let Ok(mut map) = self.participant_levels.lock() {
            map.clear();
        }
        if let Ok(mut map) = self.participant_volumes.lock() {
            map.clear();
        }
        self.moq_session = None;
        self.origin = None;
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.connection = ConnectionState::Disconnected;
        s.tracks.clear();
    }
}

// ---------------------------------------------------------------------------
// Bridge registry
// ---------------------------------------------------------------------------

/// Live bridges by publisher id.
///
/// `mod.rs`'s `get_bridge` creates a bridge — and spawns the
/// bridge's engine thread and runtime — on every miss, so a read-only poll
/// for a publisher that never connected (or was disconnected and removed)
/// leaks one engine per polled id. Read-only pollers must use
/// [`bridge_or_none`]; mutating entry points may use [`bridge_or_create`].
static BRIDGES: OnceLock<StdMutex<HashMap<String, NativeBridge>>> = OnceLock::new();

fn bridges() -> &'static StdMutex<HashMap<String, NativeBridge>> {
    BRIDGES.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// The bridge for `publisher_id`, created on first use.
pub fn bridge_or_create(publisher_id: &str) -> NativeBridge {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(publisher_id.to_string())
        .or_default()
        .clone()
}

/// The bridge for `publisher_id` if one was ever created — `None` otherwise.
/// The lookup for read-only pollers: it never spawns an engine.
pub fn bridge_or_none(publisher_id: &str) -> Option<NativeBridge> {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(publisher_id)
        .cloned()
}

/// Forget the bridge for `publisher_id` (after a disconnect).
pub fn remove_bridge(publisher_id: &str) {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(publisher_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_is_never_opened_while_muted() {
        // A publisher that starts muted (the default) arms without touching
        // the input device — whatever else is true.
        assert_eq!(
            decide_open_input(/*is_muted=*/ true, /*armed=*/ true, /*input_stream_open=*/ false),
            MicDecision::KeepClosed
        );
        assert_eq!(decide_open_input(true, false, false), MicDecision::KeepClosed);
        assert_eq!(decide_open_input(true, true, true), MicDecision::KeepClosed);
    }

    #[test]
    fn first_unmute_opens_the_mic_for_an_armed_publisher() {
        // StartPublishing while muted left `publishing_armed` set with no
        // stream; the user's unmute is what opens the device.
        assert_eq!(decide_open_input(false, true, false), MicDecision::OpenInput);
    }

    #[test]
    fn unmute_leaves_the_device_alone_for_listeners_and_open_streams() {
        // Not armed: a listener unmuting, or a publisher after
        // StopPublishing / Disconnect.
        assert_eq!(decide_open_input(false, false, false), MicDecision::KeepClosed);
        // Mid-session mute → unmute: the stream is already open and the
        // encoding thread resumes on the flag; no second stream.
        assert_eq!(decide_open_input(false, true, true), MicDecision::KeepClosed);
    }

    #[test]
    fn input_opens_exactly_when_unmuted_armed_and_closed() {
        for is_muted in [false, true] {
            for armed in [false, true] {
                for input_stream_open in [false, true] {
                    let expected = if !is_muted && armed && !input_stream_open {
                        MicDecision::OpenInput
                    } else {
                        MicDecision::KeepClosed
                    };
                    assert_eq!(
                        decide_open_input(is_muted, armed, input_stream_open),
                        expected,
                        "is_muted={is_muted} armed={armed} open={input_stream_open}"
                    );
                }
            }
        }
    }

    #[test]
    fn quic_varint_encode_known_vectors() {
        // 1-byte range [0, 63]
        assert_eq!(encode_quic_varint(0), vec![0x00]);
        assert_eq!(encode_quic_varint(63), vec![0x3F]);
        // 2-byte range [64, 2^14)
        assert_eq!(encode_quic_varint(64), vec![0x40, 0x40]);
        assert_eq!(encode_quic_varint(16383), vec![0x7F, 0xFF]);
        // 4-byte range [2^14, 2^30)
        assert_eq!(encode_quic_varint(20000), vec![0x80, 0x00, 0x4E, 0x20]);
        assert_eq!(encode_quic_varint(1_000_000), vec![0x80, 0x0F, 0x42, 0x40]);
        // 8-byte range [2^30, 2^62): 2^30 = 0x40000000 → 62-bit payload
        // 00..40 00 00 00 after the 0xC0 prefix.
        assert_eq!(
            encode_quic_varint(1 << 30),
            vec![0xC0, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_quic_varint(u64::MAX >> 2),
            vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn quic_varint_strip_round_trip() {
        let opus = [0xF1, 0xB8, 0x4C, 0x00, 0x11, 0x42];
        for ts in [0u64, 63, 64, 20_000, 1_000_000, 1 << 30] {
            let mut frame = encode_quic_varint(ts);
            frame.extend_from_slice(&opus);
            assert_eq!(
                strip_quic_varint_prefix(&frame),
                &opus,
                "round trip failed for ts={ts}"
            );
        }
        // Malformed: varint header would overrun the payload — pass through
        // unchanged (surface rather than mask), as the reference stripper does.
        assert_eq!(strip_quic_varint_prefix(&[0x80, 0x00]), &[0x80, 0x00]);
        assert_eq!(strip_quic_varint_prefix(&[0xC0]), &[0xC0]);
        assert_eq!(strip_quic_varint_prefix(&[]), &[] as &[u8]);
    }

    #[test]
    fn quic_varint_strip_matches_reference_logic() {
        // Port of the reference listener's legacy-prefix stripper
        // (its frame stripping, including its Kotlin
        // sign-extension semantics for the 2-bit length tag). Our stripper
        // must agree with it on every leading byte value.
        fn reference_strip(payload: &[u8]) -> &[u8] {
            if payload.is_empty() {
                return payload;
            }
            // Kotlin: (payload[0].toInt() ushr 6) and 0x3 — sign-extended
            // byte, unsigned shift, mask. Equivalent to u8 top-2-bits here.
            let tag = ((payload[0] as i8 as i32) >> 6) & 0x3;
            let varint_len = 1usize << tag;
            if payload.len() < varint_len {
                return payload;
            }
            &payload[varint_len..]
        }
        let opus = [0xAA, 0xBB, 0xCC];
        for first_byte in 0u8..=255 {
            let mut frame = vec![first_byte, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
            frame.extend_from_slice(&opus);
            assert_eq!(
                strip_quic_varint_prefix(&frame),
                reference_strip(&frame),
                "divergence on leading byte 0x{first_byte:02X}"
            );
        }
    }

    /// Deterministic pseudo-noise frame: unlike a pure sine, noise keeps
    /// the encoder from collapsing the packet to a handful of bytes, so
    /// the TOC-stripped interpretation is reliably invalid (see
    /// `decode_with_fallback_*` below).
    fn noisy_opus_packet() -> Vec<u8> {
        let mut encoder =
            opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Audio)
                .expect("encoder init");
        let mut seed = 0x1234_5678u32;
        let pcm: Vec<f32> = (0..OPUS_FRAME_SIZE)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / 8_388_608.0 - 1.0) * 0.5
            })
            .collect();
        let mut packet = vec![0u8; 1024];
        let n = encoder.encode_float(&pcm, &mut packet).expect("encode");
        assert!(n > 8, "fixture packet too small to exercise stripping");
        packet.truncate(n);
        packet
    }

    #[test]
    fn decode_with_fallback_accepts_prefixed_and_bare_packets() {
        let packet = noisy_opus_packet();
        let mut output = vec![0f32; MAX_DECODE_SAMPLES];

        // Normal path: a varint-prefixed frame decodes via the stripped
        // (conforming) interpretation.
        let mut frame = encode_quic_varint(1_234_567);
        frame.extend_from_slice(&packet);
        let mut decoder = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
        let len = decode_with_fallback(&mut decoder, &frame, &mut output)
            .expect("varint-prefixed frame must decode");
        assert_eq!(len, OPUS_FRAME_SIZE);

        // Bare-packet path (old desktop builds): the stripper eats the
        // TOC byte, corrupting the primary interpretation. Precondition
        // check first, so the fallback below is genuinely exercised
        // rather than passing through the primary path.
        let stripped = strip_quic_varint_prefix(&packet);
        let mut probe = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
        assert!(
            probe.decode_float(stripped, &mut output, false).is_err(),
            "fixture must fail the stripped interpretation, otherwise the \
             bare fallback is not exercised by this test"
        );
        let mut decoder = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
        let len = decode_with_fallback(&mut decoder, &packet, &mut output)
            .expect("bare packet must decode via the fallback retry");
        assert_eq!(len, OPUS_FRAME_SIZE);
    }

    #[test]
    fn decode_with_fallback_drops_frames_invalid_under_both_interpretations() {
        let mut decoder = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono).unwrap();
        let mut output = vec![0f32; MAX_DECODE_SAMPLES];

        // Garbage with a strippable prefix (leading 0xFF → 8-byte varint):
        // both the stripped and the bare interpretation must be rejected
        // (TOC 0xFF declares more frames than the packet holds).
        let frame = [0xFFu8; 32];
        let err = decode_with_fallback(&mut decoder, &frame, &mut output)
            .expect_err("garbage must fail both interpretations");
        assert!(err.bare.is_some(), "the bare retry must have been attempted");

        // No-op strip (leading 0xFF announces an 8-byte varint but the
        // frame is 7 bytes): the retry is skipped, not duplicated —
        // `bare` stays `None` and the single error surfaces. The frame is
        // still invalid under that single interpretation (the TOC's
        // c=3 coding declares 255 frames in 5 remaining bytes).
        let err = decode_with_fallback(&mut decoder, &[0xFF; 7], &mut output)
            .expect_err("malformed frame must fail");
        assert!(err.bare.is_none(), "no retry when nothing was stripped");
    }

    #[test]
    fn group_pacer_boundaries() {
        let mut pacer = GroupPacer::default();
        // No finish before the boundary.
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        // Exactly at the boundary.
        assert!(pacer.on_frame_written());
        // Counter reset — the next window starts fresh.
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        assert!(pacer.on_frame_written());
        // Mute-edge reset: an out-of-band group close zeroes the counter.
        pacer.reset();
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        assert!(pacer.on_frame_written());
    }

    #[test]
    fn timestamp_clock_advances_across_muted_frames() {
        // The encoding thread derives timestamps as
        // `frame_index * FRAME_DURATION_US`, advancing the index on every
        // consumed 960-sample frame INCLUDING muted ones — so a mute gap is
        // a real wall-clock gap. 20 ms per frame, 50 fps.
        let frame_index_after = |frames: u64| frames * FRAME_DURATION_US;
        // 1 s of speech = 50 frames = 1_000_000 µs.
        assert_eq!(frame_index_after(50), 1_000_000);
        // A 3 s mute window between two speech bursts: timestamps jump by
        // the muted duration rather than continuing contiguously.
        let before_mute = frame_index_after(50);
        let after_mute = frame_index_after(50 + 150); // +3 s of muted frames
        assert_eq!(after_mute - before_mute, 150 * FRAME_DURATION_US);
    }

    #[test]
    fn publish_start_checks_the_track_before_anything_else() {
        // No track: an error for every mute/armed combination — never a
        // muted "armed" success, and never an open microphone.
        for is_muted in [false, true] {
            for armed in [false, true] {
                assert_eq!(
                    decide_publish_start(/*has_track=*/ false, is_muted, armed),
                    PublishStart::MissingTrack,
                    "is_muted={is_muted} armed={armed}"
                );
            }
        }
    }

    #[test]
    fn publish_start_opens_the_mic_only_for_an_unmuted_armed_publisher() {
        assert_eq!(decide_publish_start(true, true, true), PublishStart::KeepMicClosed);
        assert_eq!(decide_publish_start(true, false, true), PublishStart::OpenInput);
        assert_eq!(decide_publish_start(true, false, false), PublishStart::KeepMicClosed);
        assert_eq!(decide_publish_start(true, true, false), PublishStart::KeepMicClosed);
    }

    #[test]
    fn replace_entry_hands_the_displaced_value_over_exactly_once() {
        let mut map: HashMap<String, usize> = HashMap::new();
        let mut displaced: Vec<usize> = Vec::new();
        replace_entry(&mut map, "pk", 1, |old| displaced.push(old));
        assert!(displaced.is_empty(), "nothing to displace on a first insert");
        replace_entry(&mut map, "pk", 2, |old| displaced.push(old));
        replace_entry(&mut map, "other", 3, |old| displaced.push(old));
        assert_eq!(displaced, vec![1], "only the entry under the same key");
        assert_eq!(map["pk"], 2);
        assert_eq!(map["other"], 3);
    }

    #[test]
    fn replacing_a_tracked_task_aborts_the_displaced_one() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime");
        let _entered = rt.enter();

        let (finished, mut finished_rx) = mpsc::unbounded_channel::<&'static str>();
        let spawn_waiter = |name: &'static str| {
            let finished = finished.clone();
            let join = tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                let _ = finished.send(name);
            });
            let abort = join.abort_handle();
            (join, abort)
        };

        let mut tasks: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
        let (first_join, first) = spawn_waiter("first");
        replace_entry(&mut tasks, "pk", first, |displaced| displaced.abort());

        // The same publisher subscribes again: the displaced task is
        // aborted (a dropped handle would have left it running) and the
        // entry tracks the replacement.
        let (_second_join, second) = spawn_waiter("second");
        replace_entry(&mut tasks, "pk", second, |displaced| displaced.abort());
        assert!(!tasks["pk"].is_finished());

        rt.block_on(async {
            let err = first_join
                .await
                .expect_err("an aborted task cannot run to completion");
            assert!(err.is_cancelled());
            // The sleeper was cancelled and the replacement is still
            // sleeping: nothing reported completion.
            assert!(finished_rx.try_recv().is_err());
        });
    }

    #[test]
    fn spsc_ring_is_fifo_across_wraparound() {
        let ring = SpscSampleRing::with_capacity_samples(8);
        assert_eq!(ring.capacity(), 8);
        let mut out = [0.0f32; 4];
        // Empty: nothing to read, shortfall zero-filled.
        assert!(ring.is_empty());
        assert_eq!(ring.drain_into(&mut out, 8), 0);
        assert_eq!(out, [0.0; 4]);

        // Three in, three out per pass: both indices wrap several times.
        let mut next_pushed = 0.0f32;
        let mut next_expected = 1.0f32;
        for _ in 0..20 {
            let frame = [next_pushed + 1.0, next_pushed + 2.0, next_pushed + 3.0];
            next_pushed += 3.0;
            assert_eq!(ring.push_slice(&frame), 3);
            let got = ring.drain_into(&mut out, 8);
            assert_eq!(got, 3);
            for slot in &out[..got] {
                assert_eq!(*slot, next_expected);
                next_expected += 1.0;
            }
            assert!(ring.is_empty());
        }
        assert_eq!(next_expected, next_pushed + 1.0);
    }

    #[test]
    fn spsc_ring_rejects_beyond_capacity_and_recovers() {
        let ring = SpscSampleRing::with_capacity_samples(4);
        assert_eq!(ring.capacity(), 4);
        assert_eq!(ring.push_slice(&[1.0, 2.0, 3.0]), 3);
        // One slot free: the rest of the frame is dropped, immediately.
        assert_eq!(ring.push_slice(&[4.0, 5.0, 6.0]), 1);
        assert!(ring.is_full());
        assert_eq!(ring.push_slice(&[7.0]), 0, "a full ring accepts nothing");

        let mut out = [0.0f32; 3];
        assert_eq!(ring.drain_into(&mut out, 4), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);
        // The one sample left is read alone; the shortfall is zero-filled.
        assert_eq!(ring.drain_into(&mut out, 4), 1);
        assert_eq!(out, [4.0, 0.0, 0.0]);
        assert!(ring.is_empty());
        // Room again.
        assert_eq!(ring.push_slice(&[8.0, 9.0]), 2);
    }

    #[test]
    fn spsc_ring_cap_drops_the_oldest_audio() {
        let ring = SpscSampleRing::with_capacity_samples(16);
        assert_eq!(ring.push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 6);
        let mut out = [0.0f32; 6];
        // Buffered above the cap: the front goes so playback stays near live.
        assert_eq!(ring.drain_into(&mut out, 4), 4);
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0, 0.0, 0.0]);
        assert!(ring.is_empty());
        // Under the cap nothing is dropped.
        assert_eq!(ring.push_slice(&[7.0, 8.0]), 2);
        assert_eq!(ring.drain_into(&mut out, 4), 2);
        assert_eq!(out, [7.0, 8.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn spsc_ring_load_loop_keeps_order_and_bounds() {
        let ring = SpscSampleRing::with_capacity_samples(RING_BUFFER_MAX_SAMPLES);
        assert_eq!(ring.capacity(), 32_768);
        // The real cadence: 960-sample frames in (50/s), 480-sample pulls
        // out (100/s). The buffer fills to the cap, the cap then sheds the
        // front — and the producer is never blocked, never panics.
        let mut frame = [0.0f32; OPUS_FRAME_SIZE];
        let mut out = [0.0f32; OPUS_FRAME_SIZE / 2];
        let mut next_value = 0.0f32;
        let mut last_read = 0.0f32;
        for _ in 0..2_000 {
            for slot in frame.iter_mut() {
                next_value += 1.0;
                *slot = next_value;
            }
            let accepted = ring.push_slice(&frame);
            assert!(accepted <= OPUS_FRAME_SIZE);
            let got = ring.drain_into(&mut out, RING_BUFFER_MAX_SAMPLES);
            assert!(got <= out.len());
            for slot in &out[..got] {
                assert!(*slot > last_read, "samples must come out in order");
                last_read = *slot;
            }
            assert!(ring.len() <= ring.capacity());
        }
        // The cap engaged (otherwise ~960k samples would be buffered, far
        // more than the capacity) and every sample read was still in order.
        assert_eq!(next_value, 2_000.0 * OPUS_FRAME_SIZE as f32);
        assert!(last_read > 0.0);
    }

    #[test]
    fn spsc_ring_across_threads_delivers_every_sample_in_order() {
        const TOTAL: usize = 2_000_000;
        let ring = Arc::new(SpscSampleRing::with_capacity_samples(9600));
        let producer_ring = Arc::clone(&ring);

        let producer = std::thread::spawn(move || {
            let mut frame = [0.0f32; OPUS_FRAME_SIZE];
            let mut value = 0.0f32;
            let mut sent = 0usize;
            while sent < TOTAL {
                let frame_len = OPUS_FRAME_SIZE.min(TOTAL - sent);
                for slot in &mut frame[..frame_len] {
                    value += 1.0;
                    *slot = value;
                }
                // Wait for room instead of dropping, so every sample must
                // arrive (`len()` is the producer's conservative view).
                while producer_ring.capacity() - producer_ring.len() < frame_len {
                    std::thread::yield_now();
                }
                assert_eq!(producer_ring.push_slice(&frame[..frame_len]), frame_len);
                sent += frame_len;
            }
        });
        let consumer = std::thread::spawn(move || {
            // 240 does not divide 960: reads straddle frame boundaries.
            let mut out = [0.0f32; 240];
            let mut expected = 0.0f32;
            let mut received = 0usize;
            while received < TOTAL {
                let got = ring.drain_into(&mut out, usize::MAX);
                for slot in &out[..got] {
                    expected += 1.0;
                    assert_eq!(*slot, expected, "a sample was lost, duplicated or reordered");
                }
                received += got;
            }
        });
        producer.join().expect("producer thread");
        consumer.join().expect("consumer thread");
    }
}
