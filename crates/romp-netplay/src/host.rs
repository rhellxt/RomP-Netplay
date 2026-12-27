//! WebRTC Netplay Host engine compatible with RomM 5.5.2 and EmulatorJS `netplay.js`.
//!
//! Architecture:
//! - Signaling runs on the parent `romp-app` Tokio runtime over pure WebSocket Socket.IO.
//! - One shared H.264 video track and one shared Opus audio track feed all connected guests.
//! - A dedicated OS thread encodes latest-frame RGBA video (never blocking emulation) and
//!   drains the shared-memory 48 kHz PCM tap from `romp-runner`.
//! - Each guest gets its own `RTCPeerConnection` and `"inputs"` DataChannel (`ordered: true`);
//!   incoming JSON inputs are mapped through `RemotePadTracker` to `PadState` updates.
//! - The room outlives its connection to RomM: connected guests keep playing without it.

use crate::error::{Error, Result};
use crate::ice;
use crate::input::{DataChannelMessage, InputEvent, RemotePadTracker};
use crate::media::{AudioEncoder, EncoderInfo, StreamQuality, VideoEncoder};
use crate::new_uuid_v4;
use crate::protocol::{
    ChatMessage, IceCandidate, IceServer, IncomingSignal, OutgoingSignal, PlayerRoster, RoomExtra,
    RoomRequest,
};
use crate::rest::NetplayAuth;
use crate::signaling::{SignalingClient, SignalingEvent};
use crate::voice_mix::VoiceMixer;
use bytes::Bytes;
use futures_util::future::join_all;
use romp_proto::audio::AudioReader;
use romp_proto::msg::PadState;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use url::Url;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::data_channel_message::DataChannelMessage as WebRtcDcMsg;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::media::Sample;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::{RTCPFeedback, RTCRtpTransceiverInit};
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_remote::TrackRemote;

/// See the video loop.
const MIN_KEYFRAME_INTERVAL: Duration = Duration::from_millis(300);
/// A message to one guest that takes longer than this is dropped.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// Messages waiting for one guest; past this, new ones are dropped.
const SEND_QUEUE: usize = 64;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const VOICE_PACKET: Duration = Duration::from_millis(20);
/// The Host's own name in the voice mixer. Guests use their socket ID.
const HOST_SPEAKER: &str = "";

/// Configuration to open and host a RomM Netplay room.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub base_url: Url,
    pub auth: NetplayAuth,
    pub game_id: i64,
    pub room_name: String,
    pub player_name: String,
    pub max_players: u32,
    pub password: Option<String>,
    pub quality: StreamQuality,
    pub ice_servers: Vec<IceServer>,
}

/// Lifecycle and gameplay events emitted by `NetplayHost` to `romp-app`.
#[derive(Debug, Clone)]
pub enum HostEvent {
    RoomOpened {
        session_id: String,
        room_name: String,
    },
    PlayersChanged {
        players: Vec<String>,
        remote_ports: Vec<u8>,
    },
    RemotePad {
        port: u8,
        state: PadState,
    },
    PeerState {
        socket_id: String,
        state: String,
    },
    EncoderChanged {
        label: String,
        hw: bool,
    },
    Chat {
        slot: Option<u8>,
        message: ChatMessage,
    },
    VoicePacket {
        slot: u8,
        player_name: String,
        opus: Vec<u8>,
    },
    /// RomM can no longer be reached. The game goes on with the guests already connected, but
    /// nobody new can join and there is no chat.
    RommLost,
    Error(String),
    Stopped,
}

struct RawVideoFrame {
    width: u32,
    height: u32,
    aspect: f32,
    rgba: Vec<u8>,
}

#[derive(Default)]
struct VideoSlot {
    latest: Mutex<Option<RawVideoFrame>>,
    condvar: Condvar,
}

impl VideoSlot {
    fn push(&self, width: u32, height: u32, aspect: f32, rgba: &[u8]) {
        let mut slot = self.latest.lock().expect("video slot lock");
        match slot.as_mut() {
            Some(existing) => {
                existing.width = width;
                existing.height = height;
                existing.aspect = aspect;
                existing.rgba.clear();
                existing.rgba.extend_from_slice(rgba);
            }
            None => {
                *slot = Some(RawVideoFrame {
                    width,
                    height,
                    aspect,
                    rgba: rgba.to_vec(),
                });
            }
        }
        self.condvar.notify_one();
    }

    fn take_wait(&self, stop: &AtomicBool, timeout: Duration) -> Option<RawVideoFrame> {
        let mut slot = self.latest.lock().expect("video slot lock");
        if slot.is_none() && !stop.load(Ordering::Relaxed) {
            let (guard, _) = self
                .condvar
                .wait_timeout(slot, timeout)
                .expect("video slot wait");
            slot = guard;
        }
        slot.take()
    }

    fn wake(&self) {
        self.condvar.notify_all();
    }
}

/// Running Netplay Host handle. Dropping it stops hosting and closes the room cleanly.
pub struct NetplayHost {
    stop_flag: Arc<AtomicBool>,
    video_slot: Arc<VideoSlot>,
    keyframe_flag: Arc<AtomicBool>,
    quality: Arc<AtomicU8>,
    audio_reader: Arc<AudioReader>,
    chat_tx: mpsc::UnboundedSender<String>,
    voice_tx: mpsc::UnboundedSender<Vec<u8>>,
    shutdown_tx: Option<mpsc::UnboundedSender<()>>,
    video_thread: Option<std::thread::JoinHandle<()>>,
    audio_thread: Option<std::thread::JoinHandle<()>>,
}

impl NetplayHost {
    /// Starts hosting a Netplay room on the given Tokio runtime.
    pub fn start(
        rt: &tokio::runtime::Handle,
        config: HostConfig,
        audio_reader: Arc<AudioReader>,
        on_event: impl Fn(HostEvent) + Send + Sync + 'static,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let video_slot = Arc::new(VideoSlot::default());
        let keyframe_flag = Arc::new(AtomicBool::new(true));
        let has_peers = Arc::new(AtomicBool::new(false));
        let (chat_tx, chat_rx) = mpsc::unbounded_channel();
        let (voice_tx, voice_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();
        let quality = Arc::new(AtomicU8::new(quality_to_u8(config.quality)));

        let video_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_H264.to_owned(),
                clock_rate: 90_000,
                sdp_fmtp_line:
                    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                        .to_owned(),
                ..Default::default()
            },
            "video".to_owned(),
            "romp-netplay".to_owned(),
        ));

        let audio_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                ..Default::default()
            },
            "audio".to_owned(),
            "romp-netplay".to_owned(),
        ));

        audio_reader.set_active(true);

        // Known once the video thread has looked for a GPU encoder, which can take seconds.
        let encoder_info = Arc::new(Mutex::new(None));
        let (encoder_tx, encoder_rx) = mpsc::unbounded_channel();
        let on_event: Arc<dyn Fn(HostEvent) + Send + Sync> = Arc::new(on_event);

        // Video encoder thread (latest-frame-wins, never blocks the game loop).
        let video_thread = {
            let stop = Arc::clone(&stop_flag);
            let slot = Arc::clone(&video_slot);
            let kf = Arc::clone(&keyframe_flag);
            let peers = Arc::clone(&has_peers);
            let track = Arc::clone(&video_track);
            let rt_handle = rt.clone();
            let qual = Arc::clone(&quality);
            let enc_info = Arc::clone(&encoder_info);
            let ev_cb = Arc::clone(&on_event);
            std::thread::Builder::new()
                .name("romp-netplay-video".into())
                .spawn(move || {
                    video_encode_loop(
                        stop, slot, kf, peers, track, rt_handle, qual, enc_info, encoder_tx, ev_cb,
                    );
                })
                .ok()
        };

        // Audio encoder thread (drains 48 kHz stereo PCM shm tap -> 20 ms Opus packets).
        let audio_thread = {
            let stop = Arc::clone(&stop_flag);
            let reader = Arc::clone(&audio_reader);
            let peers = Arc::clone(&has_peers);
            let track = Arc::clone(&audio_track);
            let rt_handle = rt.clone();
            std::thread::Builder::new()
                .name("romp-netplay-audio".into())
                .spawn(move || {
                    audio_encode_loop(stop, reader, peers, track, rt_handle);
                })
                .ok()
        };

        let task_stop = Arc::clone(&stop_flag);
        let task_kf = Arc::clone(&keyframe_flag);
        let task_peers = Arc::clone(&has_peers);
        let task_audio = Arc::clone(&audio_reader);
        let task_enc_info = Arc::clone(&encoder_info);
        rt.spawn(async move {
            if let Err(err) = run_host(
                config,
                video_track,
                audio_track,
                task_kf,
                task_peers,
                task_enc_info,
                encoder_rx,
                chat_rx,
                voice_rx,
                shutdown_rx,
                Arc::clone(&on_event),
            )
            .await
            {
                on_event(HostEvent::Error(err.to_string()));
            }
            // After `stop()` the audio may already belong to the next room.
            if !task_stop.swap(true, Ordering::AcqRel) {
                task_audio.set_active(false);
            }
            on_event(HostEvent::Stopped);
        });

        Self {
            stop_flag,
            video_slot,
            keyframe_flag,
            quality,
            audio_reader,
            chat_tx,
            voice_tx,
            shutdown_tx: Some(shutdown_tx),
            video_thread,
            audio_thread,
        }
    }

    /// Updates the Host video streaming quality live without disconnecting guests.
    pub fn set_quality(&self, quality: StreamQuality) {
        self.quality
            .store(quality_to_u8(quality), Ordering::Relaxed);
        self.keyframe_flag.store(true, Ordering::Release);
    }

    /// Broadcasts a chat message to all connected players in the room.
    pub fn send_chat(&self, message: String) {
        let trimmed = message.trim();
        if !trimmed.is_empty() && !self.stop_flag.load(Ordering::Relaxed) {
            let _ = self.chat_tx.send(trimmed.to_string());
        }
    }

    /// Broadcasts one 20 ms mono Opus voice packet from the Host (`P1`) to all guests.
    pub fn send_voice(&self, opus: Vec<u8>) {
        if !self.stop_flag.load(Ordering::Relaxed) && !opus.is_empty() {
            let _ = self.voice_tx.send(opus);
        }
    }

    /// Submits the latest RGBA8888 frame from the emulator without blocking.
    pub fn push_video_frame(&self, width: u32, height: u32, aspect: f32, rgba: &[u8]) {
        if !self.stop_flag.load(Ordering::Relaxed) {
            self.video_slot.push(width, height, aspect, rgba);
        }
    }

    /// Gracefully stops hosting, notifies guests, leaves the RomM room, and halts encoders.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.audio_reader.set_active(false);
        self.video_slot.wake();
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        // Detach encoder threads on stop so shutting down an external HW encoder pipe
        // can never block the UI thread; both threads observe `stop_flag` and exit cleanly.
        self.video_thread.take();
        self.audio_thread.take();
    }
}

impl Drop for NetplayHost {
    fn drop(&mut self) {
        self.stop();
    }
}

fn quality_to_u8(q: StreamQuality) -> u8 {
    match q {
        StreamQuality::Low => 0,
        StreamQuality::Balanced => 1,
        StreamQuality::High => 2,
    }
}

#[allow(clippy::too_many_arguments)]
fn video_encode_loop(
    stop: Arc<AtomicBool>,
    slot: Arc<VideoSlot>,
    keyframe_flag: Arc<AtomicBool>,
    has_peers: Arc<AtomicBool>,
    track: Arc<TrackLocalStaticSample>,
    rt: tokio::runtime::Handle,
    quality_atomic: Arc<AtomicU8>,
    encoder_info: Arc<Mutex<Option<EncoderInfo>>>,
    encoder_changed: mpsc::UnboundedSender<()>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) {
    let publish = |info: &EncoderInfo| {
        if let Ok(mut current) = encoder_info.lock() {
            *current = Some(info.clone());
        }
        let _ = encoder_changed.send(());
        on_event(HostEvent::EncoderChanged {
            label: info.label.clone(),
            hw: info.is_hardware,
        });
    };
    let mut current_quality =
        StreamQuality::from_index(i32::from(quality_atomic.load(Ordering::Relaxed)));
    let mut encoder = VideoEncoder::with_quality(current_quality);
    let mut last_info = encoder.active_encoder_info();
    publish(&last_info);
    let mut last_sent = Instant::now();
    let mut last_keyframe: Option<Instant> = None;
    // Kept to show guests who join while the game is paused.
    let mut last_frame: Option<RawVideoFrame> = None;
    let mut repeats = 0u32;
    let mut min_interval = current_quality.min_frame_interval();

    while !stop.load(Ordering::Relaxed) {
        let wait = if repeats > 0 { 16 } else { 50 };
        let fresh = slot.take_wait(&stop, Duration::from_millis(wait));
        let is_still = fresh.is_none();
        if fresh.is_some() {
            last_frame = fresh;
        }
        let Some(frame) = last_frame.as_ref() else {
            continue;
        };
        if !has_peers.load(Ordering::Relaxed) {
            continue;
        }
        // Every guest can ask for keyframes, which are large: a few per second are enough.
        let may_keyframe = last_keyframe.is_none_or(|t| t.elapsed() >= MIN_KEYFRAME_INTERVAL);
        if is_still {
            if may_keyframe && keyframe_flag.load(Ordering::Acquire) {
                repeats = encoder.frames_to_keyframe();
            }
            if repeats == 0 {
                continue;
            }
            repeats -= 1;
        } else {
            repeats = 0;
        }
        let requested_quality =
            StreamQuality::from_index(i32::from(quality_atomic.load(Ordering::Relaxed)));
        if requested_quality != current_quality {
            current_quality = requested_quality;
            min_interval = current_quality.min_frame_interval();
            encoder.set_quality(current_quality);
            info!(quality = ?current_quality, "Netplay stream quality updated live");
        }
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(last_sent);
        let force_kf = may_keyframe && keyframe_flag.swap(false, Ordering::AcqRel);
        if force_kf {
            last_keyframe = Some(now);
        } else if elapsed < min_interval {
            continue;
        }
        let duration = elapsed.clamp(Duration::from_millis(16), Duration::from_millis(100));
        last_sent = now;

        let mut encoded_batch = Vec::with_capacity(4);
        let res = encoder.encode_rgba_batch(
            frame.width,
            frame.height,
            frame.aspect,
            &frame.rgba,
            force_kf,
            &mut encoded_batch,
        );
        let active_now = encoder.active_encoder_info();
        if active_now != last_info {
            last_info = active_now;
            publish(&last_info);
        }
        match res {
            Ok(()) => {
                let count = encoded_batch.len().max(1) as u32;
                let per_frame = (duration / count).max(Duration::from_millis(8));
                for data in encoded_batch {
                    let sample = Sample {
                        data,
                        duration: per_frame,
                        ..Default::default()
                    };
                    if let Err(err) = rt.block_on(track.write_sample(&sample)) {
                        debug!("video write_sample error: {err}");
                    }
                }
            }
            Err(err) => {
                warn!("H.264 encode error: {err}");
            }
        }
    }
}

fn audio_encode_loop(
    stop: Arc<AtomicBool>,
    reader: Arc<AudioReader>,
    has_peers: Arc<AtomicBool>,
    track: Arc<TrackLocalStaticSample>,
    rt: tokio::runtime::Handle,
) {
    let mut encoder = match AudioEncoder::new() {
        Ok(enc) => enc,
        Err(err) => {
            warn!("failed to initialize Opus encoder: {err}");
            return;
        }
    };
    let mut pcm = Vec::with_capacity(4096);
    let mut packets = Vec::with_capacity(4);
    let packet_duration = Duration::from_millis(20);

    while !stop.load(Ordering::Relaxed) {
        pcm.clear();
        let read = reader.read_into(&mut pcm);
        if read == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        if !has_peers.load(Ordering::Relaxed) {
            continue;
        }
        packets.clear();
        if let Err(err) = encoder.push_pcm(&pcm, &mut packets) {
            warn!("Opus encode error: {err}");
            continue;
        }
        for data in packets.drain(..) {
            let sample = Sample {
                data,
                duration: packet_duration,
                ..Default::default()
            };
            if let Err(err) = rt.block_on(track.write_sample(&sample)) {
                debug!("audio write_sample error: {err}");
            }
        }
    }
}

type OnEvent = Arc<dyn Fn(HostEvent) + Send + Sync>;

const NO_PORT: u8 = u8::MAX;

/// What a peer's callbacks share with the room: they outlive changes to the peer's port, and must
/// do nothing once the peer has been replaced or has left.
struct PeerLink {
    port: AtomicU8,
    live: AtomicBool,
}

impl PeerLink {
    fn new(port: Option<u8>) -> Arc<Self> {
        Arc::new(Self {
            port: AtomicU8::new(port.unwrap_or(NO_PORT)),
            live: AtomicBool::new(true),
        })
    }

    fn port(&self) -> Option<u8> {
        Some(self.port.load(Ordering::Relaxed)).filter(|p| *p != NO_PORT)
    }

    fn is_live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }
}

/// The guests' controllers. Ports change under the same lock as buttons, so a button never lands on
/// a port its player has just left.
struct Pads {
    tracker: Mutex<RemotePadTracker>,
    on_event: OnEvent,
}

impl Pads {
    fn new(on_event: OnEvent) -> Arc<Self> {
        Arc::new(Self {
            tracker: Mutex::new(RemotePadTracker::new()),
            on_event,
        })
    }

    fn with(&self, change: impl FnOnce(&mut RemotePadTracker) -> Vec<(u8, PadState)>) {
        let mut tracker = match self.tracker.lock() {
            Ok(tracker) => tracker,
            Err(poisoned) => poisoned.into_inner(),
        };
        for (port, state) in change(&mut tracker) {
            (self.on_event)(HostEvent::RemotePad { port, state });
        }
    }

    /// The port is always the one the room gave this guest, whatever `event` says.
    fn input(&self, link: &PeerLink, mut event: InputEvent) {
        self.with(|tracker| {
            let Some(port) = link.port().filter(|_| link.is_live()) else {
                return Vec::new();
            };
            event.player = port;
            tracker.apply(event).into_iter().collect()
        });
    }

    /// Lets go of everything the guest holds.
    fn release(&self, link: &PeerLink) {
        self.with(|tracker| {
            link.port()
                .filter(|_| link.is_live())
                .and_then(|port| tracker.clear_port(port))
                .into_iter()
                .collect()
        });
    }

    /// Releases the port and ignores whatever this peer still sends.
    fn retire(&self, link: &PeerLink) {
        self.with(|tracker| {
            let port = link.port().filter(|_| link.is_live());
            link.live.store(false, Ordering::Relaxed);
            port.and_then(|port| tracker.clear_port(port))
                .into_iter()
                .collect()
        });
    }

    /// Gives each guest a new port, keeping what they hold.
    fn assign(&self, ports: &[(Arc<PeerLink>, u8)]) {
        self.with(|tracker| {
            let changed: Vec<_> = ports
                .iter()
                .filter(|(link, port)| link.port() != Some(*port))
                .collect();
            let moves: Vec<_> = changed
                .iter()
                .map(|(link, port)| (link.port(), Some(*port)))
                .collect();
            for (link, port) in changed {
                link.port.store(*port, Ordering::Relaxed);
            }
            tracker.move_ports(&moves)
        });
    }
}

/// Ports for guests RomM no longer lists but who are still connected. RomM renumbers the others, so
/// each keeps its port only if nobody listed needs it.
fn ports_off_roster(listed: &[u8], unlisted: &[Option<u8>]) -> Vec<u8> {
    let mut taken: HashSet<u8> = listed.iter().copied().collect();
    taken.insert(0);
    let mut out = vec![NO_PORT; unlisted.len()];
    for (slot, port) in out.iter_mut().zip(unlisted) {
        if let Some(port) = port.filter(|p| !taken.contains(p)) {
            taken.insert(port);
            *slot = port;
        }
    }
    for slot in out.iter_mut().filter(|slot| **slot == NO_PORT) {
        if let Some(free) = (1..NO_PORT).find(|p| !taken.contains(p)) {
            taken.insert(free);
            *slot = free;
        }
    }
    out
}

enum PeerMsg {
    /// For the `inputs` channel.
    Text(String),
    /// For RomP guests: one speaker's packet, for the `voice` channel.
    Voice(Bytes),
    /// For browsers: everyone's voice, mixed.
    Mixed(Vec<u8>),
}

enum NoteKind {
    State(RTCPeerConnectionState),
    /// The guest said goodbye, or closed the connection.
    Left,
}

/// Something that happened to one peer, for the room loop.
struct Note {
    sid: String,
    link: Arc<PeerLink>,
    kind: NoteKind,
}

struct PeerEntry {
    pc: Arc<RTCPeerConnection>,
    dc: Arc<RTCDataChannel>,
    link: Arc<PeerLink>,
    out: mpsc::Sender<PeerMsg>,
    writer: tokio::task::AbortHandle,
    name: String,
    state: RTCPeerConnectionState,
    pending_candidates: Vec<RTCIceCandidateInit>,
    remote_desc_set: bool,
    offer_id: u32,
}

impl PeerEntry {
    /// Never waits: a guest whose network stopped must not hold up the others.
    fn send(&self, msg: PeerMsg) {
        let _ = self.out.try_send(msg);
    }

    /// Connected, or lost so recently that it may recover by itself.
    fn may_live(&self) -> bool {
        matches!(
            self.state,
            RTCPeerConnectionState::Connected | RTCPeerConnectionState::Disconnected
        )
    }
}

impl Drop for PeerEntry {
    fn drop(&mut self) {
        self.writer.abort();
    }
}

async fn close_peer(pc: Arc<RTCPeerConnection>) {
    match tokio::time::timeout(CLOSE_TIMEOUT, pc.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(error = %err, "Closing a WebRTC peer"),
        Err(_) => warn!("A WebRTC peer took too long to close"),
    }
}

/// Delivers one guest's messages, so that only this task waits if they can't be sent.
async fn write_to_peer(
    mut messages: mpsc::Receiver<PeerMsg>,
    inputs: Arc<RTCDataChannel>,
    voice: Arc<RTCDataChannel>,
    voice_track: Arc<TrackLocalStaticSample>,
) {
    while let Some(msg) = messages.recv().await {
        let send = async {
            match msg {
                PeerMsg::Text(text) => {
                    let _ = inputs.send_text(text).await;
                }
                PeerMsg::Voice(packet) => {
                    let _ = voice.send(&packet).await;
                }
                PeerMsg::Mixed(opus) => {
                    let _ = voice_track
                        .write_sample(&Sample {
                            data: Bytes::from(opus),
                            duration: VOICE_PACKET,
                            ..Default::default()
                        })
                        .await;
                }
            }
        };
        if tokio::time::timeout(SEND_TIMEOUT, send).await.is_err() {
            debug!("A message to a guest took too long and was dropped");
        }
    }
}

fn host_info(info: &EncoderInfo) -> String {
    serde_json::json!({
        "type": "host-info",
        "encoder": info.label,
        "hw": info.is_hardware,
    })
    .to_string()
}

/// The room while it is open.
struct Room {
    user_id: String,
    player_name: String,
    api: webrtc::api::API,
    ice_servers: Vec<RTCIceServer>,
    signaling: Arc<SignalingClient>,
    /// Whether RomM can still be reached.
    online: bool,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Arc<TrackLocalStaticSample>,
    keyframe_flag: Arc<AtomicBool>,
    has_peers: Arc<AtomicBool>,
    encoder_info: Arc<Mutex<Option<EncoderInfo>>>,
    guest_voice_tx: mpsc::UnboundedSender<(String, Arc<PeerLink>, Vec<u8>)>,
    notes_tx: mpsc::UnboundedSender<Note>,
    pads: Arc<Pads>,
    peers: HashMap<String, PeerEntry>,
    roster: PlayerRoster,
    mixer: VoiceMixer,
    last_speaking: HashMap<u8, Instant>,
    next_offer_id: u32,
    on_event: OnEvent,
}

#[allow(clippy::too_many_arguments)]
async fn run_host(
    config: HostConfig,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Arc<TrackLocalStaticSample>,
    keyframe_flag: Arc<AtomicBool>,
    has_peers: Arc<AtomicBool>,
    encoder_info: Arc<Mutex<Option<EncoderInfo>>>,
    mut encoder_rx: mpsc::UnboundedReceiver<()>,
    mut chat_rx: mpsc::UnboundedReceiver<String>,
    mut voice_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: mpsc::UnboundedReceiver<()>,
    on_event: OnEvent,
) -> Result<()> {
    let api = build_webrtc_api()?;
    let session_id = new_uuid_v4();
    let user_id = new_uuid_v4();
    let request = RoomRequest {
        extra: RoomExtra {
            sessionid: session_id.clone(),
            userid: user_id.clone(),
            domain: config.base_url.host_str().map(str::to_string),
            game_id: config.game_id,
            room_name: config.room_name.clone(),
            player_name: config.player_name.clone(),
        },
        max_players: Some(config.max_players.clamp(2, 4)),
        password: config.password.clone().filter(|p| !p.is_empty()),
    };
    let open = async {
        let ice_servers = ice::resolve(&config.ice_servers, &config.base_url, &config.auth).await;
        let (signaling, events) = SignalingClient::connect(&config.base_url, &config.auth).await?;
        signaling.open_room(&request).await?;
        Ok::<_, Error>((ice_servers, signaling, events))
    };
    let (ice_servers, signaling, mut events) = tokio::select! {
        _ = shutdown_rx.recv() => {
            info!("Netplay Host stopped before the room opened");
            return Ok(());
        }
        opened = open => opened?,
    };

    info!(
        session_id = %session_id,
        room = %config.room_name,
        game_id = config.game_id,
        "Netplay Host room opened"
    );
    on_event(HostEvent::RoomOpened {
        session_id,
        room_name: config.room_name,
    });

    let (guest_voice_tx, mut guest_voice_rx) = mpsc::unbounded_channel();
    let (notes_tx, mut notes_rx) = mpsc::unbounded_channel();
    let mut room = Room {
        user_id,
        player_name: config.player_name,
        api,
        ice_servers,
        signaling: Arc::new(signaling),
        online: true,
        video_track,
        audio_track,
        keyframe_flag,
        has_peers,
        encoder_info,
        guest_voice_tx,
        notes_tx,
        pads: Pads::new(Arc::clone(&on_event)),
        peers: HashMap::new(),
        roster: PlayerRoster::default(),
        mixer: VoiceMixer::default(),
        last_speaking: HashMap::new(),
        next_offer_id: 0,
        on_event,
    };
    let mut mix_timer = tokio::time::interval(VOICE_PACKET);

    let result = loop {
        tokio::select! {
            _ = shutdown_rx.recv() => {
                info!("Netplay Host stopping on user request");
                break Ok(());
            }
            Some(text) = chat_rx.recv() => {
                let payload = ChatMessage::to_data_message(&room.user_id, &room.player_name, &text);
                if let Err(err) = room.signaling.send_data_message(&payload) {
                    warn!(error = %err, "Failed to send host chat message");
                }
            }
            Some(()) = encoder_rx.recv() => room.announce_encoder(),
            Some(opus) = voice_rx.recv() => {
                if !room.mixer.is_active() {
                    mix_timer.reset();
                }
                let name = room.player_name.clone();
                room.relay_voice(HOST_SPEAKER, 0, &name, &opus);
            }
            Some((sid, link, opus)) = guest_voice_rx.recv() => {
                if !room.mixer.is_active() {
                    mix_timer.reset();
                }
                room.guest_voice(&sid, &link, opus);
            }
            _ = mix_timer.tick(), if room.mixer.is_active() => room.send_mixed_voice(),
            Some(note) = notes_rx.recv() => {
                room.handle_note(note);
                if !room.online && room.peers.is_empty() {
                    break Err(Error::RommLost);
                }
            }
            ev = events.recv(), if room.online => match ev {
                Some(SignalingEvent::UsersUpdated(roster)) => room.users_updated(roster).await,
                Some(SignalingEvent::WebRtcSignal(signal)) => room.signal(signal).await,
                Some(SignalingEvent::DataMessage(msg)) => room.data_message(&msg),
                Some(SignalingEvent::Disconnected) | None => {
                    if !room.romm_lost() {
                        break Err(Error::RommLost);
                    }
                }
            },
        }
    };
    room.close().await;
    result
}

impl Room {
    async fn users_updated(&mut self, roster: PlayerRoster) {
        if roster.index_of_user(&self.user_id).is_none() {
            warn!("RomM sent a player list without the Host; ignoring it");
            return;
        }
        let mut listed = Vec::new();
        for (idx, (uid, info)) in roster.entries().iter().enumerate() {
            if *uid == self.user_id || info.socket_id == self.signaling.socket_id() {
                continue;
            }
            if let Ok(port) = u8::try_from(idx) {
                listed.push((info.socket_id.clone(), info.player_name.clone(), port));
            }
        }

        // RomM drops a guest whose connection to it falls, even if the one to us is fine.
        let gone: Vec<String> = self
            .peers
            .iter()
            .filter(|(sid, entry)| !listed.iter().any(|(l, ..)| l == *sid) && !entry.may_live())
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in gone {
            self.remove_peer(&sid);
        }

        self.roster = roster;
        self.assign_ports(&listed);
        for (sid, name, port) in listed {
            if !self.peers.contains_key(&sid) {
                info!(peer_sid = %sid, player = %name, port, "Creating WebRTC peer for guest");
                self.add_peer(sid, name, port).await;
            }
        }
        if !self.peers.is_empty() {
            self.keyframe_flag.store(true, Ordering::Release);
        }
        self.announce_players();
    }

    /// Follows RomM's numbering, which changes for everyone after a player who leaves.
    fn assign_ports(&self, listed: &[(String, String, u8)]) {
        let mut ports: Vec<(Arc<PeerLink>, u8)> = Vec::new();
        for (sid, _, port) in listed {
            if let Some(entry) = self.peers.get(sid) {
                ports.push((Arc::clone(&entry.link), *port));
            }
        }
        let mut unlisted: Vec<&PeerEntry> = self
            .peers
            .iter()
            .filter(|(sid, _)| !listed.iter().any(|(l, ..)| l == *sid))
            .map(|(_, entry)| entry)
            .collect();
        unlisted.sort_by_key(|entry| entry.link.port());
        let taken: Vec<u8> = listed.iter().map(|(.., port)| *port).collect();
        let current: Vec<Option<u8>> = unlisted.iter().map(|entry| entry.link.port()).collect();
        for (entry, port) in unlisted.iter().zip(ports_off_roster(&taken, &current)) {
            if entry.link.port() != Some(port) {
                // They no longer hear from RomM, so nobody else will tell them.
                entry.send(PeerMsg::Text(
                    serde_json::json!({ "type": "player-slot", "slot": port }).to_string(),
                ));
            }
            ports.push((Arc::clone(&entry.link), port));
        }
        self.pads.assign(&ports);
    }

    fn announce_players(&self) {
        self.has_peers
            .store(!self.peers.is_empty(), Ordering::Release);
        let mut players: Vec<(u8, String)> = Vec::new();
        if self.online {
            for (idx, (_, info)) in self.roster.entries().iter().enumerate() {
                if let Ok(port) = u8::try_from(idx) {
                    players.push((port, info.player_name.clone()));
                }
            }
        } else {
            players.push((0, self.player_name.clone()));
        }
        for (sid, entry) in &self.peers {
            let shown = self.online && self.roster.index_of_socket(sid).is_some();
            if let Some(port) = entry.link.port().filter(|_| !shown) {
                players.push((port, entry.name.clone()));
            }
        }
        players.sort();
        (self.on_event)(HostEvent::PlayersChanged {
            remote_ports: players
                .iter()
                .map(|(p, _)| *p)
                .filter(|p| *p != 0)
                .collect(),
            players: players.into_iter().map(|(_, name)| name).collect(),
        });
    }

    async fn add_peer(&mut self, sid: String, name: String, port: u8) {
        self.next_offer_id = self.next_offer_id.wrapping_add(1);
        match self.create_peer(&sid, name, port).await {
            Ok(entry) => {
                self.peers.insert(sid, entry);
                self.has_peers.store(true, Ordering::Release);
                self.keyframe_flag.store(true, Ordering::Release);
            }
            // The guest asks again if no offer arrives.
            Err(err) => warn!(peer_sid = %sid, error = %err, "Failed to create a WebRTC peer"),
        }
    }

    fn remove_peer(&mut self, sid: &str) {
        self.mixer.remove(sid);
        if let Some(entry) = self.peers.remove(sid) {
            self.pads.retire(&entry.link);
            tokio::spawn(close_peer(Arc::clone(&entry.pc)));
        }
    }

    fn handle_note(&mut self, note: Note) {
        let Some(entry) = self.peers.get_mut(&note.sid) else {
            return;
        };
        if !Arc::ptr_eq(&entry.link, &note.link) {
            return; // About a connection that was already replaced.
        }
        let listed = self.online && self.roster.index_of_socket(&note.sid).is_some();
        let over = match note.kind {
            NoteKind::State(state) => {
                entry.state = state;
                (self.on_event)(HostEvent::PeerState {
                    socket_id: note.sid.clone(),
                    state: state.to_string(),
                });
                matches!(
                    state,
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                )
            }
            NoteKind::Left => true,
        };
        if over {
            if listed {
                // They may ask for a new connection; if they left, RomM will say so.
                entry.state = RTCPeerConnectionState::Closed;
                self.pads.release(&entry.link);
            } else {
                info!(peer_sid = %note.sid, "A guest outside RomM's list left");
                self.remove_peer(&note.sid);
                self.announce_players();
            }
        }
    }

    /// RomM can't be reached any more. Returns whether there is anyone to go on playing with.
    fn romm_lost(&mut self) -> bool {
        self.online = false;
        let waiting: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, entry)| !entry.may_live())
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in waiting {
            self.remove_peer(&sid);
        }
        warn!(
            guests = self.peers.len(),
            "Netplay signaling disconnected; the game goes on with the guests already connected"
        );
        if self.peers.is_empty() {
            return false;
        }
        self.announce_players();
        (self.on_event)(HostEvent::RommLost);
        true
    }

    async fn signal(&mut self, signal: IncomingSignal) {
        let sender = signal.sender;

        if signal.request_renegotiate {
            let Some((port, name)) = self.roster.index_of_socket(&sender).and_then(|port| {
                let (_, info) = self.roster.entries().get(usize::from(port))?;
                Some((port, info.player_name.clone()))
            }) else {
                warn!(peer_sid = %sender, "Renegotiation request from someone not in the room");
                return;
            };
            info!(peer_sid = %sender, "Guest requested WebRTC renegotiation");
            self.remove_peer(&sender);
            self.add_peer(sender, name, port).await;
            return;
        }

        let Some(entry) = self.peers.get_mut(&sender) else {
            debug!(peer_sid = %sender, "ignoring WebRTC signal for unknown peer");
            return;
        };

        if let Some(answer) = signal.answer {
            if answer.offer_id.is_some_and(|id| id != entry.offer_id) {
                info!(peer_sid = %sender, "Ignoring the answer to an offer that was replaced");
                return;
            }
            match RTCSessionDescription::answer(answer.sdp) {
                Ok(desc) => {
                    if let Err(err) = entry.pc.set_remote_description(desc).await {
                        warn!(peer_sid = %sender, "set_remote_description failed: {err}");
                        return;
                    }
                    entry.remote_desc_set = true;
                    for cand in entry.pending_candidates.drain(..) {
                        if let Err(err) = entry.pc.add_ice_candidate(cand).await {
                            debug!(peer_sid = %sender, "queued add_ice_candidate ignored: {err}");
                        }
                    }
                    self.keyframe_flag.store(true, Ordering::Release);
                }
                Err(err) => warn!(peer_sid = %sender, "invalid SDP answer: {err}"),
            }
        }

        if let Some(cand) = signal.candidate {
            if cand.is_stale(Some(entry.offer_id)) {
                debug!(peer_sid = %sender, "Ignoring a candidate of a replaced connection");
                return;
            }
            let init = RTCIceCandidateInit {
                candidate: cand.candidate,
                sdp_mid: cand.sdp_mid,
                sdp_mline_index: cand.sdp_mline_index,
                username_fragment: cand.username_fragment,
            };
            if entry.remote_desc_set {
                if let Err(err) = entry.pc.add_ice_candidate(init).await {
                    debug!(peer_sid = %sender, "add_ice_candidate ignored: {err}");
                }
            } else {
                entry.pending_candidates.push(init);
            }
        }
    }

    fn data_message(&self, msg: &serde_json::Value) {
        let Some(chat) = ChatMessage::from_data_message(msg) else {
            debug!("netplay data-message: {msg}");
            return;
        };
        let slot = self.roster.index_of_user(&chat.from).or_else(|| {
            self.roster
                .entries()
                .iter()
                .position(|(_, info)| info.player_name == chat.player_name)
                .and_then(|i| u8::try_from(i).ok())
        });
        (self.on_event)(HostEvent::Chat {
            slot,
            message: chat,
        });
    }

    fn announce_encoder(&self) {
        let info = self.encoder_info.lock().ok().and_then(|i| i.clone());
        if let Some(info) = info {
            for entry in self.peers.values() {
                entry.send(PeerMsg::Text(host_info(&info)));
            }
        }
    }

    fn guest_voice(&mut self, sid: &str, link: &Arc<PeerLink>, opus: Vec<u8>) {
        let Some(entry) = self.peers.get(sid) else {
            return;
        };
        let Some(slot) = entry.link.port().filter(|_| Arc::ptr_eq(&entry.link, link)) else {
            return;
        };
        let name = entry.name.clone();
        self.relay_voice(sid, slot, &name, &opus);
        (self.on_event)(HostEvent::VoicePacket {
            slot,
            player_name: name,
            opus,
        });
    }

    /// Sends one speaker's packet to everyone else: as it is to RomP, through the mixer to browsers.
    fn relay_voice(&mut self, speaker: &str, slot: u8, name: &str, opus: &[u8]) {
        let mut packet = Vec::with_capacity(1 + opus.len());
        packet.push(slot);
        packet.extend_from_slice(opus);
        let packet = Bytes::from(packet);
        let announce = self
            .last_speaking
            .get(&slot)
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
        if announce {
            self.last_speaking.insert(slot, Instant::now());
        }
        let speaking = serde_json::json!({
            "type": "voice-speaking",
            "slot": slot,
            "player_name": name,
        });
        for (_, entry) in self.peers.iter().filter(|(sid, _)| *sid != speaker) {
            entry.send(PeerMsg::Voice(packet.clone()));
            if announce {
                entry.send(PeerMsg::Text(speaking.to_string()));
            }
        }
        if !self.peers.is_empty() {
            self.mixer.push(speaker, opus);
        }
    }

    fn send_mixed_voice(&mut self) {
        for (sid, opus) in self.mixer.tick(self.peers.keys().map(String::as_str)) {
            if let Some(entry) = self.peers.get(sid) {
                entry.send(PeerMsg::Mixed(opus));
            }
        }
    }

    /// Tells the guests, lets the message leave, and closes everything.
    async fn close(mut self) {
        self.has_peers.store(false, Ordering::Release);
        let peers: Vec<PeerEntry> = self.peers.drain().map(|(_, entry)| entry).collect();
        let goodbye = serde_json::to_string(&DataChannelMessage::host_left()).unwrap_or_default();
        join_all(peers.iter().map(|entry| {
            tokio::time::timeout(
                Duration::from_millis(300),
                entry.dc.send_text(goodbye.clone()),
            )
        }))
        .await;
        if !peers.is_empty() {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        for entry in &peers {
            self.pads.retire(&entry.link);
        }
        join_all(peers.iter().map(|entry| close_peer(Arc::clone(&entry.pc)))).await;
        if self.online {
            if let Err(err) = self.signaling.leave_room().await {
                debug!(error = %err, "RomM did not confirm leaving the room");
            }
        }
    }

    async fn create_peer(&self, sid: &str, name: String, port: u8) -> Result<PeerEntry> {
        let config = RTCConfiguration {
            ice_servers: self.ice_servers.clone(),
            ..Default::default()
        };
        let pc = Arc::new(
            self.api
                .new_peer_connection(config)
                .await
                .map_err(|e| Error::Protocol(format!("new_peer_connection: {e}")))?,
        );
        let link = PeerLink::new(Some(port));
        match self.set_up_peer(&pc, sid, name, &link).await {
            Ok(entry) => Ok(entry),
            Err(err) => {
                self.pads.retire(&link);
                tokio::spawn(close_peer(pc));
                Err(err)
            }
        }
    }

    async fn set_up_peer(
        &self,
        pc: &Arc<RTCPeerConnection>,
        sid: &str,
        name: String,
        link: &Arc<PeerLink>,
    ) -> Result<PeerEntry> {
        let video_sender = pc
            .add_track(Arc::clone(&self.video_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .map_err(|e| Error::Protocol(format!("add video track: {e}")))?;
        let audio_sender = pc
            .add_track(Arc::clone(&self.audio_track) as Arc<dyn TrackLocal + Send + Sync>)
            .await
            .map_err(|e| Error::Protocol(format!("add audio track: {e}")))?;

        // Per-peer sendrecv Opus voice track for browser WebRTC voice chat (no echo to sender).
        let voice_track = Arc::new(TrackLocalStaticSample::new(
            RTCRtpCodecCapability {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48_000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                ..Default::default()
            },
            "voice".to_owned(),
            "romp-voice".to_owned(),
        ));
        let voice_transceiver = pc
            .add_transceiver_from_track(
                Arc::clone(&voice_track) as Arc<dyn TrackLocal + Send + Sync>,
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Sendrecv,
                    send_encodings: Vec::new(),
                }),
            )
            .await
            .map_err(|e| Error::Protocol(format!("add voice transceiver: {e}")))?;
        let voice_sender = voice_transceiver.sender().await;

        // webrtc-rs needs the RTCP of every sender to be read.
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while voice_sender.read(&mut buf).await.is_ok() {}
        });
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while audio_sender.read(&mut buf).await.is_ok() {}
        });
        // On the video one, PLI/FIR ask for a keyframe.
        let keyframe = Arc::clone(&self.keyframe_flag);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while let Ok((packets, _)) = video_sender.read(&mut buf).await {
                for pkt in packets {
                    let pkt = pkt.as_any();
                    if pkt.downcast_ref::<PictureLossIndication>().is_some()
                        || pkt.downcast_ref::<FullIntraRequest>().is_some()
                    {
                        keyframe.store(true, Ordering::Release);
                    }
                }
            }
        });

        // A browser's microphone arrives as an audio track.
        {
            let sid = sid.to_owned();
            let link = Arc::clone(link);
            let tx = self.guest_voice_tx.clone();
            pc.on_track(Box::new(
                move |track: Arc<TrackRemote>, _receiver, _transceiver| {
                    let (sid, link, tx) = (sid.clone(), Arc::clone(&link), tx.clone());
                    Box::pin(async move {
                        let mime = track.codec().capability.mime_type.to_lowercase();
                        if !mime.contains("opus") {
                            return;
                        }
                        tokio::spawn(async move {
                            while let Ok((rtp, _)) = track.read_rtp().await {
                                // Skip empty / 1–3 byte Opus DTX silence frames.
                                if rtp.payload.len() > 3 {
                                    let packet = rtp.payload.to_vec();
                                    let _ = tx.send((sid.clone(), Arc::clone(&link), packet));
                                }
                            }
                        });
                    })
                },
            ));
        }

        // `"inputs"` matches EmulatorJS `netplay.js`.
        let dc = pc
            .create_data_channel(
                "inputs",
                Some(RTCDataChannelInit {
                    ordered: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| Error::Protocol(format!("create inputs datachannel: {e}")))?;
        // Unordered and unreliable `"voice"`, for low-latency Opus voice chat with RomP guests.
        let voice_dc = pc
            .create_data_channel(
                "voice",
                Some(RTCDataChannelInit {
                    ordered: Some(false),
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| Error::Protocol(format!("create voice datachannel: {e}")))?;

        {
            let sid = sid.to_owned();
            let link = Arc::clone(link);
            let tx = self.guest_voice_tx.clone();
            voice_dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                if let Some((_, opus)) = msg.data.split_first().filter(|(_, o)| !o.is_empty()) {
                    let _ = tx.send((sid.clone(), Arc::clone(&link), opus.to_vec()));
                }
                Box::pin(async {})
            }));
        }

        let note = {
            let sid = sid.to_owned();
            let link = Arc::clone(link);
            let tx = self.notes_tx.clone();
            move |kind| {
                let _ = tx.send(Note {
                    sid: sid.clone(),
                    link: Arc::clone(&link),
                    kind,
                });
            }
        };

        let (out, messages) = mpsc::channel(SEND_QUEUE);
        // Tell the guest which encoder is in use once the channel opens. If it isn't known yet,
        // `announce_encoder` does it.
        {
            let out = out.clone();
            let info = Arc::clone(&self.encoder_info);
            dc.on_open(Box::new(move || {
                if let Some(info) = info.lock().ok().and_then(|i| i.clone()) {
                    let _ = out.try_send(PeerMsg::Text(host_info(&info)));
                }
                Box::pin(async {})
            }));
        }
        {
            let note = note.clone();
            dc.on_close(Box::new(move || {
                note(NoteKind::Left);
                Box::pin(async {})
            }));
        }
        {
            let pads = Arc::clone(&self.pads);
            let link = Arc::clone(link);
            let note = note.clone();
            let sid = sid.to_owned();
            dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                match serde_json::from_slice::<DataChannelMessage>(&msg.data) {
                    Ok(DataChannelMessage::Input(event)) => pads.input(&link, event),
                    Ok(DataChannelMessage::Control { kind }) => {
                        if kind == "guest-left" {
                            note(NoteKind::Left);
                        }
                    }
                    Err(err) => {
                        debug!(peer_sid = %sid, error = %err, "Ignoring a malformed input message");
                    }
                }
                Box::pin(async {})
            }));
        }

        // Trickle ICE candidates to RomM's `webrtc-signal` relay.
        {
            let signaling = Arc::clone(&self.signaling);
            let target = sid.to_owned();
            let offer_id = Some(self.next_offer_id);
            pc.on_ice_candidate(Box::new(move |cand: Option<RTCIceCandidate>| {
                if let Some(Ok(json)) = cand.map(|c| c.to_json()) {
                    let wire = IceCandidate {
                        candidate: json.candidate,
                        sdp_mid: json.sdp_mid,
                        sdp_mline_index: json.sdp_mline_index,
                        username_fragment: json.username_fragment,
                        offer_id,
                    };
                    let signal = OutgoingSignal::candidate(target.clone(), wire);
                    if let Err(err) = signaling.send_signal(&signal) {
                        debug!("failed to send ICE candidate: {err}");
                    }
                }
                Box::pin(async {})
            }));
        }

        {
            let keyframe = Arc::clone(&self.keyframe_flag);
            let pads = Arc::clone(&self.pads);
            let link = Arc::clone(link);
            let sid = sid.to_owned();
            pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
                info!(peer_sid = %sid, %state, "WebRTC peer state changed");
                match state {
                    RTCPeerConnectionState::Connected => keyframe.store(true, Ordering::Release),
                    // Nothing says when they let go of a button until they are back.
                    RTCPeerConnectionState::Disconnected
                    | RTCPeerConnectionState::Failed
                    | RTCPeerConnectionState::Closed => pads.release(&link),
                    _ => {}
                }
                note(NoteKind::State(state));
                Box::pin(async {})
            }));
        }

        let offer = pc
            .create_offer(None)
            .await
            .map_err(|e| Error::Protocol(format!("create_offer: {e}")))?;
        // Before `set_local_description`, which starts sending candidates: those that arrive ahead
        // of their offer would be taken for the previous connection's.
        self.signaling.send_signal(
            &OutgoingSignal::offer(sid, offer.sdp.clone()).with_offer_id(Some(self.next_offer_id)),
        )?;
        pc.set_local_description(offer)
            .await
            .map_err(|e| Error::Protocol(format!("set_local_description: {e}")))?;

        let writer = tokio::spawn(write_to_peer(
            messages,
            Arc::clone(&dc),
            voice_dc,
            voice_track,
        ));
        Ok(PeerEntry {
            pc: Arc::clone(pc),
            dc,
            link: Arc::clone(link),
            out,
            writer: writer.abort_handle(),
            name,
            state: RTCPeerConnectionState::New,
            pending_candidates: Vec::new(),
            remote_desc_set: false,
            offer_id: self.next_offer_id,
        })
    }
}

fn build_webrtc_api() -> Result<webrtc::api::API> {
    crate::install_crypto_provider();
    let mut media_engine = MediaEngine::default();

    let video_rtcp_feedback = vec![
        RTCPFeedback {
            typ: "goog-remb".to_owned(),
            parameter: String::new(),
        },
        RTCPFeedback {
            typ: "ccm".to_owned(),
            parameter: "fir".to_owned(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: String::new(),
        },
        RTCPFeedback {
            typ: "nack".to_owned(),
            parameter: "pli".to_owned(),
        },
    ];

    media_engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line:
                        "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                            .to_owned(),
                    rtcp_feedback: video_rtcp_feedback,
                },
                payload_type: 102,
                ..Default::default()
            },
            RTPCodecType::Video,
        )
        .map_err(|e| Error::Protocol(format!("register H.264 codec: {e}")))?;

    media_engine
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )
        .map_err(|e| Error::Protocol(format!("register Opus codec: {e}")))?;

    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut media_engine)
        .map_err(|e| Error::Protocol(format!("register interceptors: {e}")))?;

    Ok(APIBuilder::new()
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pads() -> (Arc<Pads>, Arc<Mutex<HashMap<u8, u16>>>) {
        let seen: Arc<Mutex<HashMap<u8, u16>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let pads = Pads::new(Arc::new(move |event| {
            if let HostEvent::RemotePad { port, state } = event {
                sink.lock().unwrap().insert(port, state.buttons);
            }
        }));
        (pads, seen)
    }

    fn press(pads: &Pads, link: &PeerLink, claimed_player: u8, index: u8) {
        pads.input(
            link,
            InputEvent {
                player: claimed_player,
                index,
                value: 1.0,
            },
        );
    }

    #[test]
    fn a_renumbered_guest_controls_the_new_port_and_a_newcomer_gets_their_own() {
        let (pads, seen) = pads();
        let (p2, p3) = (PeerLink::new(Some(1)), PeerLink::new(Some(2)));
        press(&pads, &p3, 2, 0);

        // P2 leaves, so RomM's list makes P3 the new P2.
        pads.retire(&p2);
        pads.assign(&[(Arc::clone(&p3), 1)]);
        press(&pads, &p3, 2, 8);
        assert_eq!(seen.lock().unwrap()[&1], 1 | 1 << 8);
        assert_eq!(seen.lock().unwrap()[&2], 0);

        let newcomer = PeerLink::new(Some(2));
        press(&pads, &newcomer, 0, 3);
        assert_eq!(seen.lock().unwrap()[&2], 1 << 3);
        assert_eq!(seen.lock().unwrap()[&1], 1 | 1 << 8);
        // Nobody reaches the Host's own port.
        assert!(!seen.lock().unwrap().contains_key(&0));
    }

    #[test]
    fn a_replaced_connection_cannot_press_or_release_anything() {
        let (pads, seen) = pads();
        let (old, new) = (PeerLink::new(Some(1)), PeerLink::new(Some(1)));
        pads.retire(&old);
        press(&pads, &new, 1, 4);
        press(&pads, &old, 1, 5);
        pads.release(&old);
        pads.retire(&old);
        assert_eq!(seen.lock().unwrap()[&1], 1 << 4);
    }

    #[test]
    fn guests_off_the_roster_keep_their_port_unless_someone_needs_it() {
        assert_eq!(ports_off_roster(&[], &[Some(1)]), [1]);
        assert_eq!(ports_off_roster(&[1], &[Some(1)]), [2]);
        assert_eq!(ports_off_roster(&[1], &[Some(1), Some(2)]), [3, 2]);
        assert_eq!(ports_off_roster(&[1, 2], &[None]), [3]);
    }
}
