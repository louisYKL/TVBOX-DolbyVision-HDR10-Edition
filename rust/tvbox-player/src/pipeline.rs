//! Multi-threaded Rust playback pipeline coordinator.
//!
//! Splits demuxing, video decoding, and audio decoding onto dedicated threads
//! linked by bounded packet queues. Every packet and frame carries a monotonic
//! playback `generation` token so seeks, source switches, and releases discard
//! stale work without blocking or leaking HDR state.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tvbox_media::hdr::HdrDecision;
use tvbox_media::output::{HdrOutputManager, OutputAction};

/// Bounded demux-to-decode packet queue depth per track.
pub const DEFAULT_PACKET_QUEUE_CAPACITY: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Clone, Debug)]
pub struct EncodedPacket {
    pub generation: u64,
    pub track: TrackKind,
    pub pts_us: i64,
    pub payload: Vec<u8>,
    pub end_of_stream: bool,
}

#[derive(Clone, Debug)]
pub struct DecodedFrame {
    pub generation: u64,
    pub track: TrackKind,
    pub pts_us: i64,
    pub hdr_decision: Option<HdrDecision>,
}

/// Pluggable decoder backend (backed by Android `AMediaCodec` on target_os="android"
/// or deterministic test codecs on host).
pub trait PacketDecoder: Send + 'static {
    fn decode(&mut self, packet: EncodedPacket) -> Option<DecodedFrame>;
    fn flush(&mut self);
}

/// Sink for rendered frames and HDR output actions.
pub trait RenderSink: Send + Sync + 'static {
    fn on_frame(&self, frame: DecodedFrame);
    fn on_hdr_action(&self, action: OutputAction);
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PipelineError {
    Thread(String),
}

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Thread(error) => write!(f, "failed to start playback worker: {error}"),
        }
    }
}

impl std::error::Error for PipelineError {}

struct PipelineShared {
    generation: AtomicU64,
    released: AtomicBool,
    display_caps: AtomicU64,
    hdr_manager: Mutex<HdrOutputManager>,
}

/// Multi-threaded playback pipeline with separate Video and Audio decode threads
/// and generation-fenced HDR output coordination.
pub struct PlaybackPipeline {
    shared: Arc<PipelineShared>,
    video_tx: Option<SyncSender<EncodedPacket>>,
    audio_tx: Option<SyncSender<EncodedPacket>>,
    video_thread: Option<JoinHandle<()>>,
    audio_thread: Option<JoinHandle<()>>,
}

impl PlaybackPipeline {
    pub fn start<V, A, S>(
        video_decoder: V,
        audio_decoder: A,
        sink: Arc<S>,
        display_caps: u32,
        queue_capacity: usize,
    ) -> Result<Self, PipelineError>
    where
        V: PacketDecoder,
        A: PacketDecoder,
        S: RenderSink,
    {
        let cap = queue_capacity.max(1);
        let (video_tx, video_rx) = sync_channel::<EncodedPacket>(cap);
        let (audio_tx, audio_rx) = sync_channel::<EncodedPacket>(cap);
        let shared = Arc::new(PipelineShared {
            generation: AtomicU64::new(1),
            released: AtomicBool::new(false),
            display_caps: AtomicU64::new(u64::from(display_caps)),
            hdr_manager: Mutex::new(HdrOutputManager::new()),
        });

        let video_shared = Arc::clone(&shared);
        let video_sink = Arc::clone(&sink);
        let video_thread = match thread::Builder::new()
            .name("tvbox-video-decode".into())
            .spawn(move || decode_loop(video_decoder, video_rx, video_shared, video_sink))
        {
            Ok(thread) => thread,
            Err(error) => return Err(PipelineError::Thread(error.to_string())),
        };

        let audio_shared = Arc::clone(&shared);
        let audio_sink = Arc::clone(&sink);
        let audio_thread = match thread::Builder::new()
            .name("tvbox-audio-decode".into())
            .spawn(move || decode_loop(audio_decoder, audio_rx, audio_shared, audio_sink))
        {
            Ok(thread) => thread,
            Err(error) => {
                shared.released.store(true, Ordering::Release);
                drop(audio_tx);
                drop(video_tx);
                let _ = video_thread.join();
                return Err(PipelineError::Thread(error.to_string()));
            }
        };

        Ok(Self {
            shared,
            video_tx: Some(video_tx),
            audio_tx: Some(audio_tx),
            video_thread: Some(video_thread),
            audio_thread: Some(audio_thread),
        })
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// Advance the playback generation (e.g. on seek, source switch, or surface reset),
    /// immediately fencing stale packets and emitting an explicit BT.709 reset action.
    pub fn advance_generation<S: RenderSink>(&self, sink: &S) -> u64 {
        let next = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let action = {
            let mut mgr = self
                .shared
                .hdr_manager
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            mgr.reset(next)
        };
        sink.on_hdr_action(action);
        next
    }

    pub fn set_display_caps(&self, caps: u32) {
        self.shared
            .display_caps
            .store(u64::from(caps), Ordering::Release);
    }

    /// Enqueue an encoded packet onto its dedicated decode thread.
    /// Drops stale packets immediately before crossing the channel.
    pub fn submit_packet(&self, packet: EncodedPacket) -> bool {
        if self.shared.released.load(Ordering::Acquire) {
            return false;
        }
        if packet.generation != self.generation() {
            return false;
        }
        let sender = match packet.track {
            TrackKind::Video => self.video_tx.as_ref(),
            TrackKind::Audio => self.audio_tx.as_ref(),
        };
        sender.is_some_and(|tx| tx.send(packet).is_ok())
    }

    pub fn release(&mut self) {
        self.shared.released.store(true, Ordering::Release);
        self.video_tx.take();
        self.audio_tx.take();
        if let Some(handle) = self.video_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.audio_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PlaybackPipeline {
    fn drop(&mut self) {
        self.release();
    }
}

fn decode_loop<D: PacketDecoder, S: RenderSink>(
    mut decoder: D,
    rx: std::sync::mpsc::Receiver<EncodedPacket>,
    shared: Arc<PipelineShared>,
    sink: Arc<S>,
) {
    let mut last_generation = shared.generation.load(Ordering::Acquire);
    loop {
        if shared.released.load(Ordering::Acquire) {
            return;
        }
        let packet = match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(pkt) => pkt,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let current_gen = shared.generation.load(Ordering::Acquire);
        if current_gen != last_generation {
            decoder.flush();
            last_generation = current_gen;
        }
        if packet.generation != current_gen {
            continue;
        }
        if let Some(frame) = decoder.decode(packet) {
            // Re-check generation after decode so a seek during decode cannot emit stale frames/HDR.
            if shared.released.load(Ordering::Acquire)
                || frame.generation != shared.generation.load(Ordering::Acquire)
            {
                continue;
            }
            if let Some(decision) = frame.hdr_decision {
                let caps = shared.display_caps.load(Ordering::Acquire) as u32;
                let action = {
                    let mut mgr = shared.hdr_manager.lock().unwrap_or_else(|p| p.into_inner());
                    mgr.accept(decision, caps).ok()
                };
                if let Some(action) = action {
                    sink.on_hdr_action(action);
                }
            }
            sink.on_frame(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tvbox_media::hdr::{Color, HdrEvidence, Mode};

    struct PassthroughDecoder {
        hdr_transfer: Option<i32>,
    }

    impl PacketDecoder for PassthroughDecoder {
        fn decode(&mut self, packet: EncodedPacket) -> Option<DecodedFrame> {
            let hdr_decision = self.hdr_transfer.map(|t| {
                HdrEvidence {
                    playback_generation: packet.generation,
                    track: 1,
                    input: Color {
                        transfer: t,
                        ..Color::default()
                    },
                    output: Some(Color {
                        transfer: t,
                        ..Color::default()
                    }),
                    native_dv: None,
                    sei: None,
                }
                .decide()
            });
            Some(DecodedFrame {
                generation: packet.generation,
                track: packet.track,
                pts_us: packet.pts_us,
                hdr_decision,
            })
        }

        fn flush(&mut self) {}
    }

    struct RecordingSink {
        video_frames: AtomicUsize,
        audio_frames: AtomicUsize,
        actions: Mutex<Vec<OutputAction>>,
    }

    impl RenderSink for RecordingSink {
        fn on_frame(&self, frame: DecodedFrame) {
            match frame.track {
                TrackKind::Video => {
                    self.video_frames.fetch_add(1, Ordering::AcqRel);
                }
                TrackKind::Audio => {
                    self.audio_frames.fetch_add(1, Ordering::AcqRel);
                }
            }
        }

        fn on_hdr_action(&self, action: OutputAction) {
            self.actions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(action);
        }
    }

    #[test]
    fn decodes_video_and_audio_in_parallel_and_fences_stale_generations() {
        let sink = Arc::new(RecordingSink {
            video_frames: AtomicUsize::new(0),
            audio_frames: AtomicUsize::new(0),
            actions: Mutex::new(Vec::new()),
        });
        let hdr10_cap = 1u32 << (Mode::Hdr10 as u8);
        let mut pipeline = PlaybackPipeline::start(
            PassthroughDecoder {
                hdr_transfer: Some(6),
            },
            PassthroughDecoder { hdr_transfer: None },
            Arc::clone(&sink),
            hdr10_cap,
            8,
        )
        .expect("test playback workers should start");

        let g1 = pipeline.generation();
        for i in 0..4 {
            assert!(pipeline.submit_packet(EncodedPacket {
                generation: g1,
                track: TrackKind::Video,
                pts_us: i * 16_666,
                payload: vec![1, 2, 3],
                end_of_stream: false,
            }));
            assert!(pipeline.submit_packet(EncodedPacket {
                generation: g1,
                track: TrackKind::Audio,
                pts_us: i * 21_333,
                payload: vec![4, 5, 6],
                end_of_stream: false,
            }));
        }

        // Wait briefly for worker threads to drain generation 1.
        for _ in 0..100 {
            if sink.video_frames.load(Ordering::Acquire) == 4
                && sink.audio_frames.load(Ordering::Acquire) == 4
            {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sink.video_frames.load(Ordering::Acquire), 4);
        assert_eq!(sink.audio_frames.load(Ordering::Acquire), 4);

        // Advance generation (seek / source switch) -> must reset to BT.709 and reject old packets.
        let g2 = pipeline.advance_generation(&*sink);
        assert_eq!(g2, g1 + 1);
        assert!(!pipeline.submit_packet(EncodedPacket {
            generation: g1,
            track: TrackKind::Video,
            pts_us: 99_999,
            payload: vec![9],
            end_of_stream: false,
        }));

        pipeline.release();
        let actions = sink.actions.lock().unwrap();
        assert!(actions.contains(&OutputAction::Apply {
            generation: g1,
            mode: Mode::Hdr10,
        }));
        assert_eq!(
            actions.last(),
            Some(&OutputAction::ResetBt709 { generation: g2 })
        );
    }
}
