//! WebRTC Netplay Host engine compatible with RomM 5.5.2 and EmulatorJS `netplay.js`.
//!
//! Architecture:
//! - Signaling runs on the parent `romp-app` Tokio runtime over pure WebSocket Socket.IO.
//! - One shared H.264 video track and one shared Opus audio track feed all connected guests.
//! - A dedicated OS thread encodes latest-frame RGBA video (never blocking emulation) and
//!   drains the shared-memory 48 kHz PCM tap from `romp-runner`.
//! - Each guest gets its own `RTCPeerConnection` and `"inputs"` DataChannel (`ordered: true`);
//!   incoming JSON inputs are mapped through `RemotePadTracker` to `PadState` updates.

use crate::error::{Error, Result};
use crate::input::{DataChannelMessage, RemotePadTracker};
use crate::media::{detect_video_encoder, AudioEncoder, EncoderInfo, StreamQuality, VideoEncoder};
use crate::new_uuid_v4;
use crate::protocol::{
    ChatMessage, IceCandidate, IceServer, IceUrls, IncomingSignal, OutgoingSignal, PlayerRoster,
    RoomExtra, RoomRequest,
};
use crate::rest::{NetplayAuth, RestClient};
use crate::signaling::{SignalingClient, SignalingEvent};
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

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun1.l.google.com:19302",
];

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

        let initial_enc = detect_video_encoder();
        let encoder_info = Arc::new(Mutex::new(initial_enc.clone()));
        let on_event: Arc<dyn Fn(HostEvent) + Send + Sync> = Arc::new(on_event);
        on_event(HostEvent::EncoderChanged {
            label: initial_enc.label,
            hw: initial_enc.is_hardware,
        });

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
                        stop, slot, kf, peers, track, rt_handle, qual, enc_info, ev_cb,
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
                chat_rx,
                voice_rx,
                shutdown_rx,
                Arc::clone(&on_event),
            )
            .await
            {
                on_event(HostEvent::Error(err.to_string()));
            }
            task_stop.store(true, Ordering::Release);
            task_audio.set_active(false);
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
    encoder_info: Arc<Mutex<EncoderInfo>>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) {
    let mut current_quality =
        StreamQuality::from_index(i32::from(quality_atomic.load(Ordering::Relaxed)));
    let mut encoder = VideoEncoder::with_quality(current_quality);
    let mut last_info = encoder.active_encoder_info();
    let mut last_sent = Instant::now();
    let mut min_interval = current_quality.min_frame_interval();

    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = slot.take_wait(&stop, Duration::from_millis(50)) else {
            continue;
        };
        if !has_peers.load(Ordering::Relaxed) {
            continue;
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
        let force_kf = keyframe_flag.swap(false, Ordering::AcqRel);
        if !force_kf && elapsed < min_interval {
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
            last_info = active_now.clone();
            *encoder_info.lock().expect("encoder_info lock") = active_now.clone();
            on_event(HostEvent::EncoderChanged {
                label: active_now.label,
                hw: active_now.is_hardware,
            });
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

struct PeerEntry {
    pc: Arc<RTCPeerConnection>,
    dc: Arc<RTCDataChannel>,
    voice_dc: Arc<RTCDataChannel>,
    voice_track: Arc<TrackLocalStaticSample>,
    pending_candidates: Vec<RTCIceCandidateInit>,
    remote_desc_set: bool,
    port: Option<u8>,
}

#[allow(clippy::too_many_arguments)]
async fn run_host(
    config: HostConfig,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Arc<TrackLocalStaticSample>,
    keyframe_flag: Arc<AtomicBool>,
    has_peers: Arc<AtomicBool>,
    encoder_info: Arc<Mutex<EncoderInfo>>,
    mut chat_rx: mpsc::UnboundedReceiver<String>,
    mut voice_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: mpsc::UnboundedReceiver<()>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) -> Result<()> {
    let ice_servers = resolve_ice_servers(&config).await;
    let api = build_webrtc_api()?;

    let (signaling, mut events) = SignalingClient::connect(&config.base_url, &config.auth).await?;
    let signaling = Arc::new(signaling);

    let session_id = new_uuid_v4();
    let user_id = new_uuid_v4();
    let domain = config.base_url.host_str().map(str::to_string);

    signaling
        .open_room(&RoomRequest {
            extra: RoomExtra {
                sessionid: session_id.clone(),
                userid: user_id.clone(),
                domain,
                game_id: config.game_id,
                room_name: config.room_name.clone(),
                player_name: config.player_name.clone(),
            },
            max_players: Some(config.max_players.clamp(2, 4)),
            password: config.password.clone().filter(|p| !p.is_empty()),
        })
        .await?;

    info!(
        session_id = %session_id,
        room = %config.room_name,
        game_id = config.game_id,
        "Netplay Host room opened"
    );
    on_event(HostEvent::RoomOpened {
        session_id: session_id.clone(),
        room_name: config.room_name.clone(),
    });

    let tracker = Arc::new(Mutex::new(RemotePadTracker::new()));
    let mut peers: HashMap<String, PeerEntry> = HashMap::new();
    let mut current_roster = PlayerRoster::default();
    let (guest_voice_tx, mut guest_voice_rx) = mpsc::unbounded_channel::<(String, Vec<u8>)>();
    let mut last_speaking_broadcast: HashMap<u8, Instant> = HashMap::new();

    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => {
                info!("Netplay Host stopping on user request");
                break;
            }
            Some(text) = chat_rx.recv() => {
                let payload = ChatMessage::to_data_message(&user_id, &config.player_name, &text);
                if let Err(err) = signaling.send_data_message(&payload) {
                    debug!(error = %err, "Failed to send host chat message");
                }
            }
            Some(opus) = voice_rx.recv() => {
                let mut pkt = Vec::with_capacity(1 + opus.len());
                pkt.push(0u8);
                pkt.extend_from_slice(&opus);
                let dc_bytes = bytes::Bytes::from(pkt);
                let sample = Sample {
                    data: bytes::Bytes::from(opus),
                    duration: Duration::from_millis(20),
                    ..Default::default()
                };
                let notify = last_speaking_broadcast
                    .get(&0u8)
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
                let speaking_json = if notify {
                    last_speaking_broadcast.insert(0u8, Instant::now());
                    Some(
                        serde_json::json!({
                            "type": "voice-speaking",
                            "slot": 0u8,
                            "player_name": config.player_name,
                        })
                        .to_string(),
                    )
                } else {
                    None
                };
                for entry in peers.values() {
                    let _ = entry.voice_dc.send(&dc_bytes).await;
                    let _ = entry.voice_track.write_sample(&sample).await;
                    if let Some(ref json) = speaking_json {
                        let _ = entry.dc.send_text(json.clone()).await;
                    }
                }
            }
            Some((sender_sid, opus)) = guest_voice_rx.recv() => {
                let slot = peers
                    .get(&sender_sid)
                    .and_then(|e| e.port)
                    .or_else(|| current_roster.index_of_socket(&sender_sid))
                    .unwrap_or(1);
                let player_name = current_roster
                    .entries()
                    .iter()
                    .find(|(_, info)| info.socket_id == sender_sid)
                    .map(|(_, info)| info.player_name.clone())
                    .unwrap_or_else(|| format!("P{}", slot + 1));
                on_event(HostEvent::VoicePacket {
                    slot,
                    player_name: player_name.clone(),
                    opus: opus.clone(),
                });
                let mut pkt = Vec::with_capacity(1 + opus.len());
                pkt.push(slot);
                pkt.extend_from_slice(&opus);
                let dc_bytes = bytes::Bytes::from(pkt);
                let sample = Sample {
                    data: bytes::Bytes::from(opus),
                    duration: Duration::from_millis(20),
                    ..Default::default()
                };
                let notify = last_speaking_broadcast
                    .get(&slot)
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
                let speaking_json = if notify {
                    last_speaking_broadcast.insert(slot, Instant::now());
                    Some(
                        serde_json::json!({
                            "type": "voice-speaking",
                            "slot": slot,
                            "player_name": player_name,
                        })
                        .to_string(),
                    )
                } else {
                    None
                };
                for (sid, entry) in &peers {
                    if sid != &sender_sid {
                        let _ = entry.voice_dc.send(&dc_bytes).await;
                        let _ = entry.voice_track.write_sample(&sample).await;
                        if let Some(ref json) = speaking_json {
                            let _ = entry.dc.send_text(json.clone()).await;
                        }
                    }
                }
            }
            ev = events.recv() => {
                let Some(ev) = ev else {
                    break;
                };
                match ev {
                    SignalingEvent::UsersUpdated(roster) => {
                        handle_users_updated(
                            &roster,
                            &user_id,
                            &api,
                            &ice_servers,
                            &signaling,
                            &video_track,
                            &audio_track,
                            &keyframe_flag,
                            &has_peers,
                            &encoder_info,
                            &guest_voice_tx,
                            &tracker,
                            &mut peers,
                            &on_event,
                        )
                        .await;
                        current_roster = roster;
                    }
                    SignalingEvent::WebRtcSignal(signal) => {
                        handle_incoming_signal(
                            signal,
                            &current_roster,
                            &api,
                            &ice_servers,
                            &signaling,
                            &video_track,
                            &audio_track,
                            &keyframe_flag,
                            &has_peers,
                            &encoder_info,
                            &guest_voice_tx,
                            &tracker,
                            &mut peers,
                            &on_event,
                        )
                        .await;
                    }
                    SignalingEvent::DataMessage(msg) => {
                        if let Some(chat) = ChatMessage::from_data_message(&msg) {
                            let slot = current_roster.index_of_user(&chat.from).or_else(|| {
                                current_roster
                                    .entries()
                                    .iter()
                                    .position(|(_, info)| info.player_name == chat.player_name)
                                    .and_then(|i| u8::try_from(i).ok())
                            });
                            on_event(HostEvent::Chat {
                                slot,
                                message: chat,
                            });
                        } else {
                            debug!("netplay data-message: {msg}");
                        }
                    }
                    SignalingEvent::Disconnected => {
                        warn!("Netplay signaling disconnected");
                        break;
                    }
                }
            }
        }
    }

    // Notify all connected guests first and allow SCTP to flush before closing PeerConnections.
    has_peers.store(false, Ordering::Release);
    let host_left = serde_json::to_string(&DataChannelMessage::host_left()).unwrap_or_default();
    let drained: Vec<PeerEntry> = peers.drain().map(|(_, e)| e).collect();
    for entry in &drained {
        let _ = entry.dc.send_text(host_left.clone()).await;
    }
    if !drained.is_empty() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    for entry in drained {
        if let Some(port) = entry.port {
            if let Some((p, cleared)) = tracker.lock().expect("tracker lock").clear_port(port) {
                on_event(HostEvent::RemotePad {
                    port: p,
                    state: cleared,
                });
            }
        }
        let _ = entry.pc.close().await;
    }
    let _ = signaling.leave_room().await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_users_updated(
    roster: &PlayerRoster,
    host_user_id: &str,
    api: &webrtc::api::API,
    ice_servers: &[RTCIceServer],
    signaling: &Arc<SignalingClient>,
    video_track: &Arc<TrackLocalStaticSample>,
    audio_track: &Arc<TrackLocalStaticSample>,
    keyframe_flag: &Arc<AtomicBool>,
    has_peers: &Arc<AtomicBool>,
    encoder_info: &Arc<Mutex<EncoderInfo>>,
    guest_voice_tx: &mpsc::UnboundedSender<(String, Vec<u8>)>,
    tracker: &Arc<Mutex<RemotePadTracker>>,
    peers: &mut HashMap<String, PeerEntry>,
    on_event: &Arc<dyn Fn(HostEvent) + Send + Sync>,
) {
    let mut active_sids = HashSet::new();
    let mut names = Vec::with_capacity(roster.len());
    let mut remote_ports = Vec::new();

    for (idx, (uid, info)) in roster.entries().iter().enumerate() {
        names.push(info.player_name.clone());
        if uid == host_user_id || info.socket_id == signaling.socket_id() {
            continue;
        }
        let port = u8::try_from(idx).ok();
        if let Some(p) = port {
            remote_ports.push(p);
        }
        active_sids.insert(info.socket_id.clone());

        if let Some(existing) = peers.get_mut(&info.socket_id) {
            existing.port = port;
            continue;
        }

        info!(peer_sid = %info.socket_id, player = %info.player_name, ?port, "Creating WebRTC peer for guest");
        match create_peer_and_offer(
            api,
            ice_servers,
            info.socket_id.clone(),
            port,
            Arc::clone(signaling),
            Arc::clone(video_track),
            Arc::clone(audio_track),
            Arc::clone(keyframe_flag),
            Arc::clone(encoder_info),
            guest_voice_tx.clone(),
            Arc::clone(tracker),
            Arc::clone(on_event),
        )
        .await
        {
            Ok(entry) => {
                peers.insert(info.socket_id.clone(), entry);
            }
            Err(err) => {
                warn!(peer_sid = %info.socket_id, "failed to create WebRTC peer: {err}");
            }
        }
    }

    // Drop any peers that left the room and clear their controller ports.
    let gone: Vec<String> = peers
        .keys()
        .filter(|sid| !active_sids.contains(*sid))
        .cloned()
        .collect();
    for sid in gone {
        if let Some(entry) = peers.remove(&sid) {
            if let Some(port) = entry.port {
                if let Some((p, cleared)) = tracker.lock().expect("tracker lock").clear_port(port) {
                    on_event(HostEvent::RemotePad {
                        port: p,
                        state: cleared,
                    });
                }
            }
            let _ = entry.pc.close().await;
        }
    }

    has_peers.store(!peers.is_empty(), Ordering::Release);
    if !peers.is_empty() {
        keyframe_flag.store(true, Ordering::Release);
    }

    on_event(HostEvent::PlayersChanged {
        players: names,
        remote_ports,
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_incoming_signal(
    signal: IncomingSignal,
    roster: &PlayerRoster,
    api: &webrtc::api::API,
    ice_servers: &[RTCIceServer],
    signaling: &Arc<SignalingClient>,
    video_track: &Arc<TrackLocalStaticSample>,
    audio_track: &Arc<TrackLocalStaticSample>,
    keyframe_flag: &Arc<AtomicBool>,
    has_peers: &Arc<AtomicBool>,
    encoder_info: &Arc<Mutex<EncoderInfo>>,
    guest_voice_tx: &mpsc::UnboundedSender<(String, Vec<u8>)>,
    tracker: &Arc<Mutex<RemotePadTracker>>,
    peers: &mut HashMap<String, PeerEntry>,
    on_event: &Arc<dyn Fn(HostEvent) + Send + Sync>,
) {
    let sender = signal.sender;

    if signal.request_renegotiate {
        info!(peer_sid = %sender, "Guest requested WebRTC renegotiation");
        if let Some(old) = peers.remove(&sender) {
            let _ = old.pc.close().await;
        }
        let port = roster.index_of_socket(&sender);
        match create_peer_and_offer(
            api,
            ice_servers,
            sender.clone(),
            port,
            Arc::clone(signaling),
            Arc::clone(video_track),
            Arc::clone(audio_track),
            Arc::clone(keyframe_flag),
            Arc::clone(encoder_info),
            guest_voice_tx.clone(),
            Arc::clone(tracker),
            Arc::clone(on_event),
        )
        .await
        {
            Ok(entry) => {
                peers.insert(sender, entry);
                has_peers.store(true, Ordering::Release);
                keyframe_flag.store(true, Ordering::Release);
            }
            Err(err) => warn!("renegotiate failed: {err}"),
        }
        return;
    }

    let Some(entry) = peers.get_mut(&sender) else {
        debug!(peer_sid = %sender, "ignoring WebRTC signal for unknown peer");
        return;
    };

    if let Some(answer) = signal.answer {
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
                keyframe_flag.store(true, Ordering::Release);
            }
            Err(err) => warn!(peer_sid = %sender, "invalid SDP answer: {err}"),
        }
    }

    if let Some(cand) = signal.candidate {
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

#[allow(clippy::too_many_arguments)]
async fn create_peer_and_offer(
    api: &webrtc::api::API,
    ice_servers: &[RTCIceServer],
    peer_sid: String,
    assigned_port: Option<u8>,
    signaling: Arc<SignalingClient>,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Arc<TrackLocalStaticSample>,
    keyframe_flag: Arc<AtomicBool>,
    encoder_info: Arc<Mutex<EncoderInfo>>,
    guest_voice_tx: mpsc::UnboundedSender<(String, Vec<u8>)>,
    tracker: Arc<Mutex<RemotePadTracker>>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) -> Result<PeerEntry> {
    let config = RTCConfiguration {
        ice_servers: ice_servers.to_vec(),
        ..Default::default()
    };
    let pc = Arc::new(
        api.new_peer_connection(config)
            .await
            .map_err(|e| Error::Protocol(format!("new_peer_connection: {e}")))?,
    );

    let video_sender = pc
        .add_track(Arc::clone(&video_track) as Arc<dyn TrackLocal + Send + Sync>)
        .await
        .map_err(|e| Error::Protocol(format!("add video track: {e}")))?;

    let audio_sender = pc
        .add_track(Arc::clone(&audio_track) as Arc<dyn TrackLocal + Send + Sync>)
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

    // Drain RTCP packets on voice sender as required by webrtc-rs interceptors.
    tokio::spawn(async move {
        let mut buf = vec![0u8; 1500];
        while voice_sender.read(&mut buf).await.is_ok() {}
    });

    // Receive incoming browser microphone Opus RTP packets and feed them into the voice relay.
    {
        let sid = peer_sid.clone();
        let tx = guest_voice_tx.clone();
        pc.on_track(Box::new(
            move |track: Arc<TrackRemote>, _receiver, _transceiver| {
                let sid = sid.clone();
                let tx = tx.clone();
                Box::pin(async move {
                    let mime = track.codec().capability.mime_type.to_lowercase();
                    if !mime.contains("opus") {
                        return;
                    }
                    tokio::spawn(async move {
                        while let Ok((rtp, _)) = track.read_rtp().await {
                            // Skip empty / 1–3 byte Opus DTX silence frames.
                            if rtp.payload.len() > 3 {
                                let _ = tx.send((sid.clone(), rtp.payload.to_vec()));
                            }
                        }
                    });
                })
            },
        ));
    }

    // Drain RTCP packets on video sender and trigger immediate IDR keyframes on PLI/FIR.
    {
        let kf = Arc::clone(&keyframe_flag);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1500];
            while let Ok((packets, _)) = video_sender.read(&mut buf).await {
                for pkt in packets {
                    if pkt
                        .as_any()
                        .downcast_ref::<PictureLossIndication>()
                        .is_some()
                        || pkt.as_any().downcast_ref::<FullIntraRequest>().is_some()
                    {
                        kf.store(true, Ordering::Release);
                    }
                }
            }
        });
    }
    // Drain RTCP packets on audio sender as required by webrtc-rs interceptors.
    tokio::spawn(async move {
        let mut buf = vec![0u8; 1500];
        while audio_sender.read(&mut buf).await.is_ok() {}
    });

    // Create `"inputs"` DataChannel matching EmulatorJS `netplay.js`.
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

    // Create unordered, unreliable `"voice"` DataChannel for low-latency Opus voice chat.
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
        let sid = peer_sid.clone();
        let tx = guest_voice_tx;
        voice_dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
            let sid = sid.clone();
            let tx = tx.clone();
            Box::pin(async move {
                if msg.data.len() >= 2 {
                    let _ = tx.send((sid, msg.data[1..].to_vec()));
                }
            })
        }));
    }

    // Send host encoder info (GPU vs CPU) once the DataChannel opens.
    {
        let dc_open = Arc::clone(&dc);
        let enc_info = Arc::clone(&encoder_info);
        dc.on_open(Box::new(move || {
            let dc_open = Arc::clone(&dc_open);
            let info = enc_info.lock().expect("encoder_info lock").clone();
            Box::pin(async move {
                let payload = serde_json::json!({
                    "type": "host-info",
                    "encoder": info.label,
                    "hw": info.is_hardware,
                })
                .to_string();
                let _ = dc_open.send_text(payload).await;
            })
        }));
    }

    {
        let tracker = Arc::clone(&tracker);
        let on_event = Arc::clone(&on_event);
        let sid = peer_sid.clone();
        dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
            let tracker = Arc::clone(&tracker);
            let on_event = Arc::clone(&on_event);
            let sid = sid.clone();
            Box::pin(async move {
                let Ok(text) = std::str::from_utf8(&msg.data) else {
                    return;
                };
                match serde_json::from_str::<DataChannelMessage>(text) {
                    Ok(DataChannelMessage::Input(mut ev)) => {
                        if let Some(port) = assigned_port {
                            ev.player = port;
                        }
                        if let Some((port, state)) =
                            tracker.lock().expect("tracker lock").apply(ev)
                        {
                            on_event(HostEvent::RemotePad { port, state });
                        }
                    }
                    Ok(DataChannelMessage::Control { .. }) => {}
                    Err(err) => {
                        debug!(peer_sid = %sid, "ignoring malformed datachannel payload ({err}): {text}");
                    }
                }
            })
        }));
    }

    // Trickle ICE candidates to RomM's `webrtc-signal` relay.
    {
        let sig = Arc::clone(&signaling);
        let target = peer_sid.clone();
        pc.on_ice_candidate(Box::new(move |cand: Option<RTCIceCandidate>| {
            let sig = Arc::clone(&sig);
            let target = target.clone();
            Box::pin(async move {
                let Some(cand) = cand else {
                    return;
                };
                if let Ok(json) = cand.to_json() {
                    let wire = IceCandidate {
                        candidate: json.candidate,
                        sdp_mid: json.sdp_mid,
                        sdp_mline_index: json.sdp_mline_index,
                        username_fragment: json.username_fragment,
                    };
                    if let Err(err) = sig.send_signal(&OutgoingSignal::candidate(target, wire)) {
                        debug!("failed to send ICE candidate: {err}");
                    }
                }
            })
        }));
    }

    // Track connection state & emit an immediate keyframe once connected.
    {
        let kf = Arc::clone(&keyframe_flag);
        let on_event = Arc::clone(&on_event);
        let tracker = Arc::clone(&tracker);
        let sid = peer_sid.clone();
        pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
            let kf = Arc::clone(&kf);
            let on_event = Arc::clone(&on_event);
            let tracker = Arc::clone(&tracker);
            let sid = sid.clone();
            Box::pin(async move {
                info!(peer_sid = %sid, %state, "WebRTC peer state changed");
                if state == RTCPeerConnectionState::Connected {
                    kf.store(true, Ordering::Release);
                } else if matches!(
                    state,
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                ) {
                    if let Some(port) = assigned_port {
                        if let Some((p, cleared)) =
                            tracker.lock().expect("tracker lock").clear_port(port)
                        {
                            on_event(HostEvent::RemotePad {
                                port: p,
                                state: cleared,
                            });
                        }
                    }
                }
                on_event(HostEvent::PeerState {
                    socket_id: sid,
                    state: state.to_string(),
                });
            })
        }));
    }

    let offer = pc
        .create_offer(None)
        .await
        .map_err(|e| Error::Protocol(format!("create_offer: {e}")))?;
    let sdp = offer.sdp.clone();
    pc.set_local_description(offer)
        .await
        .map_err(|e| Error::Protocol(format!("set_local_description: {e}")))?;
    signaling.send_signal(&OutgoingSignal::offer(peer_sid, sdp))?;

    Ok(PeerEntry {
        pc,
        dc,
        voice_dc,
        voice_track,
        pending_candidates: Vec::new(),
        remote_desc_set: false,
        port: assigned_port,
    })
}

fn build_webrtc_api() -> Result<webrtc::api::API> {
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

async fn resolve_ice_servers(config: &HostConfig) -> Vec<RTCIceServer> {
    let mut configured = config.ice_servers.clone();
    if configured.is_empty() {
        if let Ok(rest) = RestClient::new(config.base_url.clone(), config.auth.clone()) {
            if let Ok(from_server) = rest.fetch_ice_servers().await {
                configured = from_server;
            }
        }
    }

    let mut out: Vec<RTCIceServer> = configured
        .into_iter()
        .map(|s| RTCIceServer {
            urls: match s.urls {
                IceUrls::Single(u) => vec![u],
                IceUrls::Multiple(v) => v,
            },
            username: s.username.unwrap_or_default(),
            credential: s.credential.unwrap_or_default(),
        })
        .collect();

    if out.is_empty() {
        out.push(RTCIceServer {
            urls: DEFAULT_STUN_SERVERS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            ..Default::default()
        });
    }
    out
}
