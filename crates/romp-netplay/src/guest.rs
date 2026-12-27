//! WebRTC Netplay Guest engine compatible with RomM 5.5.2, RomP Host, and EmulatorJS `netplay.js`.
//!
//! Architecture:
//! - Joins an existing RomM Netplay room via `/netplay/socket.io` (`join-room`).
//! - Negotiates a WebRTC `RTCPeerConnection` with the room's Host (accepting H.264 video + Opus audio).
//! - Depacketizes H.264 RTP packets into Annex-B access units and decodes them on a dedicated OS
//!   thread into RGBA8888 frames (latest-frame slot, zero queue buildup).
//! - Decodes incoming Opus RTP packets into 48 kHz stereo `i16` PCM stored in a bounded ring buffer.
//! - Sends local controller changes (`diff_pad_state`) over the `"inputs"` DataChannel in
//!   EmulatorJS's exact JSON format (`{"player": 1, "index": 8, "value": 1}`).

use crate::error::{Error, Result};
use crate::input::{diff_pad_state, DataChannelMessage, InputEvent};
use crate::media::{AudioDecoder, DecodedVideoFrame, VideoDecoder};
use crate::new_uuid_v4;
use crate::protocol::{
    ChatMessage, IceCandidate, IceServer, IceUrls, IncomingSignal, OutgoingSignal, PlayerRoster,
    RoomExtra, RoomRequest,
};
use crate::rest::{NetplayAuth, RestClient};
use crate::signaling::{SignalingClient, SignalingEvent};
use romp_proto::msg::PadState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use url::Url;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage as WebRtcDcMsg;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::packetizer::Depacketizer;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::track::track_remote::TrackRemote;

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun1.l.google.com:19302",
];

/// Maximum buffered stereo `i16` samples (~100 ms at 48 kHz stereo = 9600 samples).
/// Keeping this bounded prevents audio latency drift if playback stalls momentarily.
const MAX_AUDIO_QUEUE_SAMPLES: usize = 48_000 * 2 / 10;

/// Configuration to join an existing RomM Netplay room as a Guest.
#[derive(Debug, Clone)]
pub struct GuestConfig {
    pub base_url: Url,
    pub auth: NetplayAuth,
    pub game_id: i64,
    pub session_id: String,
    pub room_name: String,
    pub player_name: String,
    pub password: Option<String>,
    pub ice_servers: Vec<IceServer>,
}

/// Lifecycle events emitted by `NetplayGuest` to `romp-app`.
#[derive(Debug, Clone)]
pub enum GuestEvent {
    Joined {
        player_index: u8,
        players: Vec<String>,
    },
    PlayersChanged {
        player_index: Option<u8>,
        players: Vec<String>,
    },
    ConnectionState(String),
    HostInfo {
        encoder: String,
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
    HostLeft,
    Error(String),
    Stopped,
}

/// Shared bounded PCM queue drained by `romp-app`'s audio output callback.
pub type GuestAudioQueue = Arc<Mutex<VecDeque<i16>>>;

/// Running Netplay Guest handle. Dropping it leaves the room and closes WebRTC cleanly.
pub struct NetplayGuest {
    stop_flag: Arc<AtomicBool>,
    player_index: Arc<AtomicU8>,
    latest_video: Arc<Mutex<Option<DecodedVideoFrame>>>,
    audio_queue: GuestAudioQueue,
    last_pad: Mutex<PadState>,
    input_tx: mpsc::UnboundedSender<InputEvent>,
    chat_tx: mpsc::UnboundedSender<String>,
    voice_tx: mpsc::UnboundedSender<Vec<u8>>,
    shutdown_tx: Option<mpsc::UnboundedSender<()>>,
}

impl NetplayGuest {
    /// Connects to RomM signaling, joins the target room, and starts receiving video/audio.
    pub fn start(
        rt: &tokio::runtime::Handle,
        config: GuestConfig,
    ) -> (Self, mpsc::UnboundedReceiver<GuestEvent>) {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let player_index = Arc::new(AtomicU8::new(1));
        let latest_video: Arc<Mutex<Option<DecodedVideoFrame>>> = Arc::new(Mutex::new(None));
        let audio_queue: GuestAudioQueue =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_AUDIO_QUEUE_SAMPLES)));
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (chat_tx, chat_rx) = mpsc::unbounded_channel();
        let (voice_tx, voice_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = mpsc::unbounded_channel();

        let stop_bg = stop_flag.clone();
        let idx_bg = player_index.clone();
        let video_bg = latest_video.clone();
        let audio_bg = audio_queue.clone();

        rt.spawn(async move {
            if let Err(err) = run_guest_loop(
                config,
                stop_bg.clone(),
                idx_bg,
                video_bg,
                audio_bg,
                input_rx,
                chat_rx,
                voice_rx,
                shutdown_rx,
                event_tx.clone(),
            )
            .await
            {
                warn!(error = %err, "Netplay guest loop exited with error");
                let _ = event_tx.send(GuestEvent::Error(err.to_string()));
            }
            stop_bg.store(true, Ordering::Relaxed);
            let _ = event_tx.send(GuestEvent::Stopped);
        });

        (
            Self {
                stop_flag,
                player_index,
                latest_video,
                audio_queue,
                last_pad: Mutex::new(PadState::default()),
                input_tx,
                chat_tx,
                voice_tx,
                shutdown_tx: Some(shutdown_tx),
            },
            event_rx,
        )
    }

    /// Broadcasts a chat message to all players in the room.
    pub fn send_chat(&self, message: String) {
        let trimmed = message.trim();
        if !trimmed.is_empty() && !self.stop_flag.load(Ordering::Relaxed) {
            let _ = self.chat_tx.send(trimmed.to_string());
        }
    }

    /// Sends one 20 ms mono Opus voice packet to the Host over the `"voice"` DataChannel.
    pub fn send_voice(&self, opus: Vec<u8>) {
        if !self.stop_flag.load(Ordering::Relaxed) && !opus.is_empty() {
            let _ = self.voice_tx.send(opus);
        }
    }

    /// Takes the most recently decoded RGBA video frame, if a new one has arrived.
    pub fn take_video_frame(&self) -> Option<DecodedVideoFrame> {
        self.latest_video.lock().ok()?.take()
    }

    /// Returns a handle to the bounded 48 kHz stereo `i16` PCM audio queue.
    pub fn audio_queue(&self) -> GuestAudioQueue {
        self.audio_queue.clone()
    }

    /// Sends any changed buttons/axes from `state` to the Host over the `"inputs"` DataChannel.
    pub fn send_pad(&self, state: PadState) {
        if self.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut prev) = self.last_pad.lock() else {
            return;
        };
        if *prev == state {
            return;
        }
        let player = self.player_index.load(Ordering::Relaxed);
        let events = diff_pad_state(player, *prev, state);
        *prev = state;
        for ev in events {
            let _ = self.input_tx.send(ev);
        }
    }

    /// Requests a graceful disconnect (`leave-room` + WebRTC close).
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for NetplayGuest {
    fn drop(&mut self) {
        self.stop();
    }
}

enum InternalMsg {
    SignalOut(OutgoingSignal),
    DataChannelOpen(Arc<RTCDataChannel>),
    VoiceChannelOpen(Arc<RTCDataChannel>),
    VoiceReceived(u8, Vec<u8>),
    HostLeft,
    HostInfo { encoder: String, hw: bool },
    ConnectionState(String),
}

#[allow(clippy::too_many_arguments)]
async fn run_guest_loop(
    config: GuestConfig,
    stop_flag: Arc<AtomicBool>,
    player_index_atomic: Arc<AtomicU8>,
    latest_video: Arc<Mutex<Option<DecodedVideoFrame>>>,
    audio_queue: GuestAudioQueue,
    mut input_rx: mpsc::UnboundedReceiver<InputEvent>,
    mut chat_rx: mpsc::UnboundedReceiver<String>,
    mut voice_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: mpsc::UnboundedReceiver<()>,
    event_tx: mpsc::UnboundedSender<GuestEvent>,
) -> Result<()> {
    let ice_servers = if config.ice_servers.is_empty() {
        fetch_ice_or_default(&config.base_url, &config.auth).await
    } else {
        config.ice_servers.clone()
    };

    let (signaling, mut sig_events) =
        SignalingClient::connect(&config.base_url, &config.auth).await?;

    let userid = new_uuid_v4();
    let domain = host_domain(&config.base_url);
    let join_req = RoomRequest {
        extra: RoomExtra {
            domain: Some(domain),
            game_id: config.game_id,
            room_name: config.room_name.clone(),
            player_name: config.player_name.clone(),
            userid: userid.clone(),
            sessionid: config.session_id.clone(),
        },
        max_players: None,
        password: config.password.clone().filter(|p| !p.is_empty()),
    };

    let initial_roster = signaling.join_room(&join_req).await?;
    let my_idx = initial_roster.index_of_user(&userid).unwrap_or(1);
    player_index_atomic.store(my_idx, Ordering::Relaxed);
    let mut host_sid = initial_roster
        .entries()
        .first()
        .map(|(_, info)| info.socket_id.clone());

    info!(
        session_id = %config.session_id,
        room = %config.room_name,
        player_index = my_idx,
        host_sid = ?host_sid,
        "Joined RomM Netplay room as guest"
    );

    let _ = event_tx.send(GuestEvent::Joined {
        player_index: my_idx,
        players: roster_names(&initial_roster),
    });

    let api = build_guest_webrtc_api()?;
    let rtc_config = build_rtc_config(&ice_servers);
    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel::<InternalMsg>();

    let mut pc: Option<Arc<RTCPeerConnection>> = None;
    let mut remote_desc_set = false;
    let mut pending_candidates: Vec<IceCandidate> = Vec::new();
    let mut input_dc: Option<Arc<RTCDataChannel>> = None;
    let mut voice_dc: Option<Arc<RTCDataChannel>> = None;
    let mut current_roster = initial_roster;
    let mut was_connected = false;
    let mut offer_received = false;

    // Ask the Host to send an offer if none arrives shortly after joining.
    let renegotiate_sleep = tokio::time::sleep(Duration::from_millis(2500));
    tokio::pin!(renegotiate_sleep);
    let mut renegotiate_sent = false;

    loop {
        tokio::select! {
            _ = shutdown_rx.recv() => {
                info!("Netplay guest stopping by request");
                break;
            }
            () = &mut renegotiate_sleep, if !offer_received && !renegotiate_sent => {
                renegotiate_sent = true;
                if let Some(target) = host_sid.clone() {
                    debug!(target = %target, "No WebRTC offer yet; requesting renegotiation from host");
                    let _ = signaling.send_signal(&OutgoingSignal::request_renegotiate(target));
                }
            }
            Some(input) = input_rx.recv() => {
                if let Some(dc) = &input_dc {
                    if let Ok(text) = serde_json::to_string(&input) {
                        if let Err(err) = dc.send_text(text).await {
                            debug!(error = %err, "Failed to send guest input over DataChannel");
                        }
                    }
                }
            }
            Some(text) = chat_rx.recv() => {
                let payload = ChatMessage::to_data_message(&userid, &config.player_name, &text);
                if let Err(err) = signaling.send_data_message(&payload) {
                    debug!(error = %err, "Failed to send guest chat message");
                }
            }
            Some(opus) = voice_rx.recv() => {
                if let Some(dc) = &voice_dc {
                    let mut pkt = Vec::with_capacity(1 + opus.len());
                    pkt.push(player_index_atomic.load(Ordering::Relaxed));
                    pkt.extend_from_slice(&opus);
                    let _ = dc.send(&bytes::Bytes::from(pkt)).await;
                }
            }
            Some(msg) = internal_rx.recv() => {
                match msg {
                    InternalMsg::SignalOut(sig) => {
                        if let Err(err) = signaling.send_signal(&sig) {
                            debug!(error = %err, "Failed to send WebRTC signal");
                        }
                    }
                    InternalMsg::DataChannelOpen(dc) => {
                        info!("Guest inputs DataChannel open");
                        input_dc = Some(dc);
                    }
                    InternalMsg::VoiceChannelOpen(dc) => {
                        info!("Guest voice DataChannel open");
                        voice_dc = Some(dc);
                    }
                    InternalMsg::VoiceReceived(slot, opus) => {
                        let player_name = current_roster
                            .entries()
                            .get(usize::from(slot))
                            .map(|(_, info)| info.player_name.clone())
                            .unwrap_or_else(|| format!("P{}", slot + 1));
                        let _ = event_tx.send(GuestEvent::VoicePacket {
                            slot,
                            player_name,
                            opus,
                        });
                    }
                    InternalMsg::HostLeft => {
                        info!("Host signaled host-left");
                        let _ = event_tx.send(GuestEvent::HostLeft);
                        break;
                    }
                    InternalMsg::HostInfo { encoder, hw } => {
                        let _ = event_tx.send(GuestEvent::HostInfo { encoder, hw });
                    }
                    InternalMsg::ConnectionState(state) => {
                        if state.eq_ignore_ascii_case("connected") {
                            was_connected = true;
                        }
                        let _ = event_tx.send(GuestEvent::ConnectionState(state.clone()));
                        if was_connected
                            && matches!(
                                state.to_ascii_lowercase().as_str(),
                                "disconnected" | "failed" | "closed"
                            )
                        {
                            let _ = event_tx.send(GuestEvent::HostLeft);
                            break;
                        }
                    }
                }
            }
            maybe_ev = sig_events.recv() => {
                let Some(ev) = maybe_ev else {
                    warn!("Signaling event stream ended");
                    break;
                };
                match ev {
                    SignalingEvent::UsersUpdated(roster) => {
                        let host_missing = host_sid.as_ref().is_some_and(|hsid| {
                            !roster.entries().iter().any(|(_, info)| &info.socket_id == hsid)
                        });
                        current_roster = roster;
                        let idx = current_roster.index_of_user(&userid);
                        if let Some(i) = idx {
                            player_index_atomic.store(i, Ordering::Relaxed);
                        }
                        if host_sid.is_none() {
                            host_sid = current_roster
                                .entries()
                                .first()
                                .map(|(_, info)| info.socket_id.clone());
                        }
                        let _ = event_tx.send(GuestEvent::PlayersChanged {
                            player_index: idx,
                            players: roster_names(&current_roster),
                        });
                        if host_missing {
                            info!("Host left room roster");
                            let _ = event_tx.send(GuestEvent::HostLeft);
                            break;
                        }
                    }
                    SignalingEvent::WebRtcSignal(IncomingSignal {
                        sender,
                        offer: Some(offer),
                        ..
                    }) => {
                        offer_received = true;
                        host_sid = Some(sender.clone());
                        info!(sender = %sender, "Received WebRTC offer from host");

                        // Replace any previous peer connection on renegotiation.
                        if let Some(old_pc) = pc.take() {
                            let _ = old_pc.close().await;
                        }
                        input_dc = None;
                        voice_dc = None;

                        let new_pc = Arc::new(
                            api.new_peer_connection(rtc_config.clone())
                                .await
                                .map_err(|e| Error::Protocol(format!("create peer connection: {e}")))?,
                        );
                        attach_guest_callbacks(
                            &new_pc,
                            sender.clone(),
                            stop_flag.clone(),
                            latest_video.clone(),
                            audio_queue.clone(),
                            internal_tx.clone(),
                        );

                        let sdp = RTCSessionDescription::offer(offer.sdp)
                            .map_err(|e| Error::Protocol(format!("parse remote offer SDP: {e}")))?;
                        new_pc
                            .set_remote_description(sdp)
                            .await
                            .map_err(|e| Error::Protocol(format!("set remote description: {e}")))?;
                        remote_desc_set = true;

                        // Drain ICE candidates that arrived before the offer was applied.
                        for cand in pending_candidates.drain(..) {
                            add_remote_ice_candidate(&new_pc, cand).await;
                        }

                        let answer = new_pc
                            .create_answer(None)
                            .await
                            .map_err(|e| Error::Protocol(format!("create answer: {e}")))?;
                        new_pc
                            .set_local_description(answer.clone())
                            .await
                            .map_err(|e| Error::Protocol(format!("set local description: {e}")))?;

                        signaling.send_signal(&OutgoingSignal::answer(sender, answer.sdp))?;
                        pc = Some(new_pc);
                    }
                    SignalingEvent::WebRtcSignal(IncomingSignal {
                        candidate: Some(candidate),
                        ..
                    }) => {
                        if remote_desc_set {
                            if let Some(active_pc) = &pc {
                                add_remote_ice_candidate(active_pc, candidate).await;
                            }
                        } else {
                            pending_candidates.push(candidate);
                        }
                    }
                    SignalingEvent::Disconnected => {
                        warn!("Guest signaling disconnected");
                        let _ = event_tx.send(GuestEvent::Error("Signaling disconnected".into()));
                        break;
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
                            let _ = event_tx.send(GuestEvent::Chat {
                                slot,
                                message: chat,
                            });
                        }
                    }
                    SignalingEvent::WebRtcSignal(_) => {}
                }
            }
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    if let Some(active_pc) = pc.take() {
        let _ = active_pc.close().await;
    }
    let _ = signaling.leave_room().await;
    Ok(())
}

fn attach_guest_callbacks(
    pc: &Arc<RTCPeerConnection>,
    host_sid: String,
    stop_flag: Arc<AtomicBool>,
    latest_video: Arc<Mutex<Option<DecodedVideoFrame>>>,
    audio_queue: GuestAudioQueue,
    internal_tx: mpsc::UnboundedSender<InternalMsg>,
) {
    // Outgoing ICE candidates -> Host
    {
        let tx = internal_tx.clone();
        let target = host_sid.clone();
        pc.on_ice_candidate(Box::new(move |cand: Option<RTCIceCandidate>| {
            let tx = tx.clone();
            let target = target.clone();
            Box::pin(async move {
                let Some(cand) = cand else { return };
                let Ok(json) = cand.to_json() else { return };
                let _ = tx.send(InternalMsg::SignalOut(OutgoingSignal::candidate(
                    target,
                    IceCandidate {
                        candidate: json.candidate,
                        sdp_mid: json.sdp_mid,
                        sdp_mline_index: json.sdp_mline_index,
                        username_fragment: json.username_fragment,
                    },
                )));
            })
        }));
    }

    // Connection state notifications
    {
        let tx = internal_tx.clone();
        pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
            let tx = tx.clone();
            Box::pin(async move {
                info!(state = %state, "Guest WebRTC peer connection state");
                let _ = tx.send(InternalMsg::ConnectionState(state.to_string()));
            })
        }));
    }

    // Incoming "inputs" and "voice" DataChannels created by Host
    {
        let tx = internal_tx.clone();
        pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
            let tx = tx.clone();
            Box::pin(async move {
                if dc.label() == "voice" {
                    let dc_open = dc.clone();
                    let tx_open = tx.clone();
                    dc.on_open(Box::new(move || {
                        let dc_open = dc_open.clone();
                        let tx_open = tx_open.clone();
                        Box::pin(async move {
                            let _ = tx_open.send(InternalMsg::VoiceChannelOpen(dc_open));
                        })
                    }));
                    let tx_msg = tx.clone();
                    dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                        let tx_msg = tx_msg.clone();
                        Box::pin(async move {
                            if msg.data.len() >= 2 {
                                let _ = tx_msg.send(InternalMsg::VoiceReceived(
                                    msg.data[0],
                                    msg.data[1..].to_vec(),
                                ));
                            }
                        })
                    }));
                    return;
                }
                if dc.label() != "inputs" {
                    debug!(label = %dc.label(), "Ignoring non-inputs DataChannel");
                    return;
                }
                let dc_open = dc.clone();
                let tx_open = tx.clone();
                dc.on_open(Box::new(move || {
                    let dc_open = dc_open.clone();
                    let tx_open = tx_open.clone();
                    Box::pin(async move {
                        let _ = tx_open.send(InternalMsg::DataChannelOpen(dc_open));
                    })
                }));

                let tx_msg = tx.clone();
                dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
                    let tx_msg = tx_msg.clone();
                    Box::pin(async move {
                        if let Ok(text) = std::str::from_utf8(&msg.data) {
                            if let Ok(parsed) = serde_json::from_str::<DataChannelMessage>(text) {
                                if parsed.is_host_left() {
                                    let _ = tx_msg.send(InternalMsg::HostLeft);
                                    return;
                                }
                            }
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
                                if val.get("type").and_then(serde_json::Value::as_str)
                                    == Some("host-info")
                                {
                                    if let Some(encoder) =
                                        val.get("encoder").and_then(serde_json::Value::as_str)
                                    {
                                        let hw = val
                                            .get("hw")
                                            .and_then(serde_json::Value::as_bool)
                                            .unwrap_or(false);
                                        let _ = tx_msg.send(InternalMsg::HostInfo {
                                            encoder: encoder.to_owned(),
                                            hw,
                                        });
                                    }
                                }
                            }
                        }
                    })
                }));
            })
        }));
    }

    // Incoming H.264 video & Opus audio tracks
    {
        let pc_weak = Arc::downgrade(pc);
        pc.on_track(Box::new(
            move |track: Arc<TrackRemote>, _receiver, _transceiver| {
                let stop_flag = stop_flag.clone();
                let latest_video = latest_video.clone();
                let audio_queue = audio_queue.clone();
                let pc_weak = pc_weak.clone();
                Box::pin(async move {
                    let codec = track.codec();
                    let mime = codec.capability.mime_type.to_lowercase();
                    info!(
                        kind = %track.kind(),
                        mime = %mime,
                        ssrc = track.ssrc(),
                        "Guest received remote media track"
                    );
                    if mime.contains("h264") {
                        tokio::spawn(run_video_track_reader(
                            track,
                            pc_weak,
                            stop_flag,
                            latest_video,
                        ));
                    } else if mime.contains("opus") {
                        // Ignore the dedicated browser voice track; RomP Guest uses the `"voice"` DataChannel.
                        if track.stream_id() == "romp-voice" || track.id() == "voice" {
                            debug!(
                                "Ignoring voice RTP track on RomP Guest (using voice DataChannel)"
                            );
                        } else {
                            tokio::spawn(run_audio_track_reader(track, stop_flag, audio_queue));
                        }
                    } else {
                        warn!(mime = %mime, "Unsupported remote track codec in guest mode");
                    }
                })
            },
        ));
    }
}

async fn run_video_track_reader(
    track: Arc<TrackRemote>,
    pc_weak: std::sync::Weak<RTCPeerConnection>,
    stop_flag: Arc<AtomicBool>,
    latest_video: Arc<Mutex<Option<DecodedVideoFrame>>>,
) {
    let media_ssrc = track.ssrc();
    let got_first_frame = Arc::new(AtomicBool::new(false));
    let (au_tx, au_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);

    // Dedicated OS thread for OpenH264 software decoding so Tokio workers stay responsive.
    let stop_dec = stop_flag.clone();
    let got_first_dec = got_first_frame.clone();
    let pc_for_pli = pc_weak.clone();
    let rt_handle = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("netplay-guest-video".into())
        .spawn(move || {
            let mut decoder = match VideoDecoder::new() {
                Ok(d) => d,
                Err(err) => {
                    warn!(error = %err, "Failed to initialize guest H.264 decoder");
                    return;
                }
            };
            let mut last_pli = Instant::now() - Duration::from_secs(5);
            while !stop_dec.load(Ordering::Relaxed) {
                let Ok(au) = au_rx.recv_timeout(Duration::from_millis(100)) else {
                    continue;
                };
                match decoder.decode_annex_b(&au) {
                    Ok(Some(frame)) => {
                        got_first_dec.store(true, Ordering::Relaxed);
                        if let Ok(mut slot) = latest_video.lock() {
                            *slot = Some(frame);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        debug!(error = %err, "Guest H.264 decode error; requesting keyframe");
                        if last_pli.elapsed() >= Duration::from_secs(1) {
                            last_pli = Instant::now();
                            send_pli(&rt_handle, &pc_for_pli, media_ssrc);
                        }
                    }
                }
            }
        })
        .ok();

    // Request an initial keyframe and retry periodically until the first frame decodes.
    {
        let stop_pli = stop_flag.clone();
        let got_first = got_first_frame.clone();
        let pc_pli = pc_weak.clone();
        tokio::spawn(async move {
            for _ in 0..10 {
                if stop_pli.load(Ordering::Relaxed) || got_first.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(pc) = pc_pli.upgrade() {
                    let _ = pc
                        .write_rtcp(&[Box::new(PictureLossIndication {
                            sender_ssrc: 0,
                            media_ssrc,
                        })])
                        .await;
                }
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
        });
    }

    let mut depacketizer = H264Packet::default();
    let mut au_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut current_ts: Option<u32> = None;

    while !stop_flag.load(Ordering::Relaxed) {
        let Ok((rtp, _attrs)) = track.read_rtp().await else {
            break;
        };
        let ts = rtp.header.timestamp;
        if let Some(prev_ts) = current_ts {
            if prev_ts != ts && !au_buf.is_empty() {
                let frame = std::mem::take(&mut au_buf);
                let _ = au_tx.try_send(frame);
            }
        }
        current_ts = Some(ts);

        if let Ok(nal_bytes) = depacketizer.depacketize(&rtp.payload) {
            if !nal_bytes.is_empty() {
                au_buf.extend_from_slice(&nal_bytes);
            }
        }

        if rtp.header.marker && !au_buf.is_empty() {
            let frame = std::mem::take(&mut au_buf);
            let _ = au_tx.try_send(frame);
        }
    }
}

fn send_pli(
    rt: &tokio::runtime::Handle,
    pc_weak: &std::sync::Weak<RTCPeerConnection>,
    media_ssrc: u32,
) {
    if let Some(pc) = pc_weak.upgrade() {
        rt.spawn(async move {
            let _ = pc
                .write_rtcp(&[Box::new(PictureLossIndication {
                    sender_ssrc: 0,
                    media_ssrc,
                })])
                .await;
        });
    }
}

async fn run_audio_track_reader(
    track: Arc<TrackRemote>,
    stop_flag: Arc<AtomicBool>,
    audio_queue: GuestAudioQueue,
) {
    let mut decoder = match AudioDecoder::new() {
        Ok(d) => d,
        Err(err) => {
            warn!(error = %err, "Failed to initialize guest Opus decoder");
            return;
        }
    };

    while !stop_flag.load(Ordering::Relaxed) {
        let Ok((rtp, _attrs)) = track.read_rtp().await else {
            break;
        };
        if rtp.payload.is_empty() {
            continue;
        }
        match decoder.decode_packet(&rtp.payload) {
            Ok(pcm) => {
                if let Ok(mut q) = audio_queue.lock() {
                    if q.len() + pcm.len() > MAX_AUDIO_QUEUE_SAMPLES {
                        let excess = (q.len() + pcm.len()).saturating_sub(MAX_AUDIO_QUEUE_SAMPLES);
                        let to_drop = excess.min(q.len());
                        q.drain(..to_drop);
                    }
                    q.extend(pcm.iter().copied());
                }
            }
            Err(err) => {
                debug!(error = %err, "Guest Opus decode error");
            }
        }
    }
}

async fn add_remote_ice_candidate(pc: &RTCPeerConnection, cand: IceCandidate) {
    if cand.candidate.is_empty() {
        return;
    }
    let init = RTCIceCandidateInit {
        candidate: cand.candidate,
        sdp_mid: cand.sdp_mid,
        sdp_mline_index: cand.sdp_mline_index,
        username_fragment: cand.username_fragment,
    };
    if let Err(err) = pc.add_ice_candidate(init).await {
        debug!(error = %err, "Failed to add remote ICE candidate");
    }
}

fn build_guest_webrtc_api() -> Result<webrtc::api::API> {
    let mut media_engine = MediaEngine::default();
    let video_rtcp_feedback = vec![
        RTCPFeedback {
            typ: "nack".into(),
            parameter: String::new(),
        },
        RTCPFeedback {
            typ: "nack".into(),
            parameter: "pli".into(),
        },
        RTCPFeedback {
            typ: "ccm".into(),
            parameter: "fir".into(),
        },
    ];
    // Register common H.264 Constrained Baseline / Baseline profiles offered by both
    // RomP Host and Chrome/Firefox/Safari EmulatorJS hosts.
    for (pt, fmtp) in [
        (
            102,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        ),
        (
            104,
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f",
        ),
        (106, "packetization-mode=1"),
    ] {
        media_engine
            .register_codec(
                RTCRtpCodecParameters {
                    capability: RTCRtpCodecCapability {
                        mime_type: MIME_TYPE_H264.to_owned(),
                        clock_rate: 90_000,
                        channels: 0,
                        sdp_fmtp_line: fmtp.to_owned(),
                        rtcp_feedback: video_rtcp_feedback.clone(),
                    },
                    payload_type: pt,
                    ..Default::default()
                },
                RTPCodecType::Video,
            )
            .map_err(|e| Error::Protocol(format!("register H.264 codec: {e}")))?;
    }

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

fn build_rtc_config(ice_servers: &[IceServer]) -> RTCConfiguration {
    let mut rtc_servers: Vec<RTCIceServer> = ice_servers
        .iter()
        .filter_map(|srv| {
            let urls = match &srv.urls {
                IceUrls::Single(u) => vec![u.clone()],
                IceUrls::Multiple(v) => v.clone(),
            };
            if urls.is_empty() {
                return None;
            }
            Some(RTCIceServer {
                urls,
                username: srv.username.clone().unwrap_or_default(),
                credential: srv.credential.clone().unwrap_or_default(),
            })
        })
        .collect();

    if rtc_servers.is_empty() {
        rtc_servers.push(RTCIceServer {
            urls: DEFAULT_STUN_SERVERS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            ..Default::default()
        });
    }

    RTCConfiguration {
        ice_servers: rtc_servers,
        ..Default::default()
    }
}

async fn fetch_ice_or_default(base_url: &Url, auth: &NetplayAuth) -> Vec<IceServer> {
    if let Ok(rest) = RestClient::new(base_url.clone(), auth.clone()) {
        if let Ok(servers) = rest.fetch_ice_servers().await {
            if !servers.is_empty() {
                return servers;
            }
        }
    }
    vec![IceServer {
        urls: IceUrls::Multiple(
            DEFAULT_STUN_SERVERS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        ),
        username: None,
        credential: None,
    }]
}

fn host_domain(url: &Url) -> String {
    let host = url.host_str().unwrap_or("localhost");
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    }
}

fn roster_names(roster: &PlayerRoster) -> Vec<String> {
    roster
        .entries()
        .iter()
        .enumerate()
        .map(|(i, (_, info))| format!("P{}: {}", i + 1, info.player_name))
        .collect()
}
