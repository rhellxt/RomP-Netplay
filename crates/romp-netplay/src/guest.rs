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
use crate::ice;
use crate::input::{diff_pad_state, full_pad_state, InputEvent};
use crate::link::{LinkAction, LinkWatch};
use crate::media::{AudioDecoder, DecodedVideoFrame, VideoDecoder};
use crate::new_uuid_v4;
use crate::protocol::{
    ChatMessage, IceCandidate, IceServer, IncomingSignal, OutgoingSignal, PlayerRoster, RoomExtra,
    RoomRequest, SessionDescription,
};
use crate::rest::NetplayAuth;
use crate::signaling::{SignalingClient, SignalingEvent};
use crate::video_rx::VideoReceiver;
use romp_proto::msg::PadState;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{RecvTimeoutError, TrySendError};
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
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::track::track_remote::TrackRemote;

/// Maximum buffered stereo `i16` samples (~100 ms at 48 kHz stereo = 9600 samples).
/// Keeping this bounded prevents audio latency drift if playback stalls momentarily.
const MAX_AUDIO_QUEUE_SAMPLES: usize = 48_000 * 2 / 10;

/// A message to the Host that takes longer than this is dropped.
const SEND_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often to ask for a keyframe while one is missing.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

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
    /// The connection to the Host stopped working and a new one was requested.
    Reconnecting,
    /// RomM can no longer be reached, by this guest or by the Host. The stream goes on, without
    /// chat or new players.
    RommLost,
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
    last_pad: Arc<Mutex<PadState>>,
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
        let last_pad = Arc::new(Mutex::new(PadState::default()));
        let pad_bg = Arc::clone(&last_pad);
        let media = MediaOut {
            stop_flag: stop_flag.clone(),
            video: latest_video.clone(),
            audio: audio_queue.clone(),
        };

        rt.spawn(async move {
            if let Err(err) = run_guest_loop(
                config,
                idx_bg,
                pad_bg,
                media,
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
                last_pad,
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
    InputsOpen(Arc<RTCDataChannel>),
    InputsClosed,
    VoiceOpen(Arc<RTCDataChannel>),
    VoiceReceived(u8, Vec<u8>),
    Control(serde_json::Value),
    ConnectionState(RTCPeerConnectionState),
}

/// Sends messages of one WebRTC connection to the session, numbered so that those of a connection
/// already replaced can be told apart.
#[derive(Clone)]
struct Internal {
    connection: u32,
    tx: mpsc::UnboundedSender<(u32, InternalMsg)>,
}

impl Internal {
    fn send(&self, msg: InternalMsg) {
        let _ = self.tx.send((self.connection, msg));
    }
}

/// Whether the session goes on.
enum Flow {
    Continue,
    End,
}

/// A room this guest is in.
struct Session {
    userid: String,
    player_name: String,
    signaling: SignalingClient,
    /// Whether RomM can still be reached.
    online: bool,
    /// Whether RomM still lists the Host. It may drop out of the list and go on streaming.
    host_listed: bool,
    host_sid: Option<String>,
    roster: PlayerRoster,
    player_index: Arc<AtomicU8>,
    api: webrtc::api::API,
    rtc_config: RTCConfiguration,
    internal_tx: mpsc::UnboundedSender<(u32, InternalMsg)>,
    /// Number of the current WebRTC connection.
    connection: u32,
    pc: Option<Arc<RTCPeerConnection>>,
    link: LinkWatch,
    /// The Host's number for the current connection, if it numbers them.
    offer_id: Option<u32>,
    remote_desc_set: bool,
    pending_candidates: Vec<IceCandidate>,
    inputs: Option<Arc<RTCDataChannel>>,
    voice: Option<Arc<RTCDataChannel>>,
    /// RomP Hosts introduce themselves; only they understand `guest-left`.
    host_is_romp: bool,
    pad: Arc<Mutex<PadState>>,
    media: MediaOut,
    event_tx: mpsc::UnboundedSender<GuestEvent>,
}

#[derive(Clone)]
struct MediaOut {
    stop_flag: Arc<AtomicBool>,
    video: Arc<Mutex<Option<DecodedVideoFrame>>>,
    audio: GuestAudioQueue,
}

#[allow(clippy::too_many_arguments)]
async fn run_guest_loop(
    config: GuestConfig,
    player_index: Arc<AtomicU8>,
    pad: Arc<Mutex<PadState>>,
    media: MediaOut,
    mut input_rx: mpsc::UnboundedReceiver<InputEvent>,
    mut chat_rx: mpsc::UnboundedReceiver<String>,
    mut voice_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut shutdown_rx: mpsc::UnboundedReceiver<()>,
    event_tx: mpsc::UnboundedSender<GuestEvent>,
) -> Result<()> {
    let api = build_guest_webrtc_api()?;
    let userid = new_uuid_v4();
    let request = RoomRequest {
        extra: RoomExtra {
            domain: Some(host_domain(&config.base_url)),
            game_id: config.game_id,
            room_name: config.room_name.clone(),
            player_name: config.player_name.clone(),
            userid: userid.clone(),
            sessionid: config.session_id.clone(),
        },
        max_players: None,
        password: config.password.clone().filter(|p| !p.is_empty()),
    };
    let join = async {
        let ice_servers = ice::resolve(&config.ice_servers, &config.base_url, &config.auth).await;
        let (signaling, events) = SignalingClient::connect(&config.base_url, &config.auth).await?;
        let roster = signaling.join_room(&request).await?;
        Ok::<_, Error>((ice_servers, signaling, events, roster))
    };
    let (ice_servers, signaling, mut sig_events, roster) = tokio::select! {
        _ = shutdown_rx.recv() => {
            info!("Netplay guest stopped before joining");
            return Ok(());
        }
        joined = join => joined?,
    };

    let index = roster.index_of_user(&userid).unwrap_or(1);
    player_index.store(index, Ordering::Relaxed);
    let host_sid = roster
        .entries()
        .first()
        .map(|(_, info)| info.socket_id.clone());
    info!(
        session_id = %config.session_id,
        room = %config.room_name,
        player_index = index,
        host_sid = ?host_sid,
        "Joined RomM Netplay room as guest"
    );
    let _ = event_tx.send(GuestEvent::Joined {
        player_index: index,
        players: roster_names(&roster),
    });

    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();
    let mut session = Session {
        userid,
        player_name: config.player_name,
        signaling,
        online: true,
        host_listed: true,
        host_sid,
        roster,
        player_index,
        api,
        rtc_config: RTCConfiguration {
            ice_servers,
            ..Default::default()
        },
        internal_tx,
        connection: 0,
        pc: None,
        link: LinkWatch::new(Instant::now()),
        offer_id: None,
        remote_desc_set: false,
        pending_candidates: Vec::new(),
        inputs: None,
        voice: None,
        host_is_romp: false,
        pad,
        media,
        event_tx,
    };

    let result = loop {
        let deadline = session.link.deadline();
        let link_timer = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        let flow = tokio::select! {
            _ = shutdown_rx.recv() => {
                info!("Netplay guest stopping by request");
                Ok(Flow::End)
            }
            () = link_timer => session.link_expired(),
            Some(input) = input_rx.recv() => {
                session.send_inputs(&[input]).await;
                Ok(Flow::Continue)
            }
            Some(text) = chat_rx.recv() => {
                let payload =
                    ChatMessage::to_data_message(&session.userid, &session.player_name, &text);
                if let Err(err) = session.signaling.send_data_message(&payload) {
                    warn!(error = %err, "Failed to send guest chat message");
                }
                Ok(Flow::Continue)
            }
            Some(opus) = voice_rx.recv() => {
                session.send_voice(&opus).await;
                Ok(Flow::Continue)
            }
            Some((connection, msg)) = internal_rx.recv() => {
                if connection == session.connection {
                    session.internal(msg).await
                } else {
                    Ok(Flow::Continue)
                }
            }
            ev = sig_events.recv(), if session.online => match ev {
                Some(SignalingEvent::UsersUpdated(roster)) => Ok(session.users_updated(roster)),
                Some(SignalingEvent::WebRtcSignal(signal)) => {
                    session.signal(signal).await;
                    Ok(Flow::Continue)
                }
                Some(SignalingEvent::DataMessage(msg)) => {
                    session.data_message(&msg);
                    Ok(Flow::Continue)
                }
                Some(SignalingEvent::Disconnected) | None => session.romm_lost(),
            },
        };
        match flow {
            Ok(Flow::Continue) => {}
            Ok(Flow::End) => break Ok(()),
            Err(err) => break Err(err),
        }
    };
    session.close().await;
    result
}

impl Session {
    fn emit(&self, event: GuestEvent) {
        let _ = self.event_tx.send(event);
    }

    fn can_reach_host(&self) -> bool {
        self.online && self.host_listed && self.host_sid.is_some()
    }

    fn link_expired(&mut self) -> Result<Flow> {
        match self.link.expired(Instant::now(), self.can_reach_host()) {
            LinkAction::Wait => {}
            LinkAction::Request => {
                if let Some(target) = self.host_sid.clone() {
                    info!("No working connection to the Host; asking for a new one");
                    if self.pc.is_some() {
                        self.emit(GuestEvent::Reconnecting);
                    }
                    let request = OutgoingSignal::request_renegotiate(target);
                    if let Err(err) = self.signaling.send_signal(&request) {
                        warn!(error = %err, "Could not ask the Host for a new connection");
                    }
                }
            }
            LinkAction::GiveUp if self.host_listed => return Err(Error::HostUnreachable),
            LinkAction::GiveUp => {
                self.emit(GuestEvent::HostLeft);
                return Ok(Flow::End);
            }
        }
        Ok(Flow::Continue)
    }

    /// Does nothing while the connection is down: the whole state is sent when it is back.
    async fn send_inputs(&self, events: &[InputEvent]) {
        let Some(dc) = self.inputs.as_ref().filter(|_| self.link.is_up()) else {
            return;
        };
        for event in events {
            let Ok(text) = serde_json::to_string(event) else {
                continue;
            };
            match tokio::time::timeout(SEND_TIMEOUT, dc.send_text(text)).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => debug!(error = %err, "Failed to send guest input"),
                Err(_) => {
                    warn!("Sending guest input took too long");
                    return;
                }
            }
        }
    }

    /// The Host releases every button when a connection drops, and knows none on a new one.
    async fn send_whole_pad(&self) {
        let state = self.pad.lock().map(|p| *p).unwrap_or_default();
        let player = self.player_index.load(Ordering::Relaxed);
        self.send_inputs(&full_pad_state(player, state)).await;
    }

    async fn send_voice(&self, opus: &[u8]) {
        if let Some(dc) = self.voice.as_ref().filter(|_| self.link.is_up()) {
            let mut packet = Vec::with_capacity(1 + opus.len());
            packet.push(self.player_index.load(Ordering::Relaxed));
            packet.extend_from_slice(opus);
            let packet = bytes::Bytes::from(packet);
            let _ = tokio::time::timeout(SEND_TIMEOUT, dc.send(&packet)).await;
        }
    }

    async fn internal(&mut self, msg: InternalMsg) -> Result<Flow> {
        match msg {
            InternalMsg::SignalOut(signal) => {
                if let Err(err) = self.signaling.send_signal(&signal) {
                    debug!(error = %err, "Failed to send WebRTC signal");
                }
            }
            InternalMsg::InputsOpen(dc) => {
                info!("Guest inputs DataChannel open");
                self.inputs = Some(dc);
                self.send_whole_pad().await;
            }
            InternalMsg::InputsClosed => {
                info!("The Host closed the connection");
                if !self.can_reach_host() {
                    self.emit(GuestEvent::HostLeft);
                    return Ok(Flow::End);
                }
                self.link.failed(Instant::now());
            }
            InternalMsg::VoiceOpen(dc) => {
                info!("Guest voice DataChannel open");
                self.voice = Some(dc);
            }
            InternalMsg::VoiceReceived(slot, opus) => {
                let player_name = self
                    .roster
                    .entries()
                    .get(usize::from(slot))
                    .map(|(_, info)| info.player_name.clone())
                    .unwrap_or_else(|| format!("P{}", u16::from(slot) + 1));
                self.emit(GuestEvent::VoicePacket {
                    slot,
                    player_name,
                    opus,
                });
            }
            InternalMsg::Control(msg) => return Ok(self.control(&msg)),
            InternalMsg::ConnectionState(state) => {
                self.emit(GuestEvent::ConnectionState(state.to_string()));
                match state {
                    RTCPeerConnectionState::Connected => {
                        self.link.connected();
                        self.send_whole_pad().await;
                    }
                    RTCPeerConnectionState::Disconnected => {
                        self.link.disconnected(Instant::now());
                    }
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                        self.link.failed(Instant::now());
                    }
                    _ => {}
                }
            }
        }
        Ok(Flow::Continue)
    }

    /// Messages from the Host on the `inputs` channel.
    fn control(&mut self, msg: &serde_json::Value) -> Flow {
        match msg.get("type").and_then(serde_json::Value::as_str) {
            Some("host-left") => {
                info!("Host signaled host-left");
                self.emit(GuestEvent::HostLeft);
                return Flow::End;
            }
            Some("host-info") => {
                self.host_is_romp = true;
                if let Some(encoder) = msg.get("encoder").and_then(serde_json::Value::as_str) {
                    self.emit(GuestEvent::HostInfo {
                        encoder: encoder.to_owned(),
                        hw: msg
                            .get("hw")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                    });
                }
            }
            Some("player-slot") => {
                let slot = msg.get("slot").and_then(serde_json::Value::as_u64);
                if let Some(slot) = slot.and_then(|s| u8::try_from(s).ok()) {
                    self.player_index.store(slot, Ordering::Relaxed);
                    self.emit(GuestEvent::PlayersChanged {
                        player_index: Some(slot),
                        players: roster_names(&self.roster),
                    });
                }
            }
            _ => {}
        }
        Flow::Continue
    }

    fn users_updated(&mut self, roster: PlayerRoster) -> Flow {
        if !self.host_listed {
            return Flow::Continue; // Its numbering no longer matches the Host's.
        }
        let host_missing = self
            .host_sid
            .as_ref()
            .is_some_and(|sid| roster.index_of_socket(sid).is_none());
        if host_missing {
            if !self.link.may_live() {
                info!("Host left room roster");
                self.emit(GuestEvent::HostLeft);
                return Flow::End;
            }
            // When it means to leave, the Host says so on the DataChannel first.
            warn!("The Host lost its connection to RomM; going on without it");
            self.host_listed = false;
            self.emit(GuestEvent::RommLost);
            return Flow::Continue;
        }
        self.roster = roster;
        let index = self.roster.index_of_user(&self.userid);
        if let Some(index) = index {
            self.player_index.store(index, Ordering::Relaxed);
        }
        if self.host_sid.is_none() {
            self.host_sid = self
                .roster
                .entries()
                .first()
                .map(|(_, info)| info.socket_id.clone());
        }
        self.emit(GuestEvent::PlayersChanged {
            player_index: index,
            players: roster_names(&self.roster),
        });
        Flow::Continue
    }

    fn romm_lost(&mut self) -> Result<Flow> {
        self.online = false;
        if !self.link.may_live() {
            return Err(Error::RommLost);
        }
        warn!("Guest signaling disconnected; the stream goes on without it");
        if self.host_listed {
            self.emit(GuestEvent::RommLost);
        }
        Ok(Flow::Continue)
    }

    fn data_message(&self, msg: &serde_json::Value) {
        let Some(chat) = ChatMessage::from_data_message(msg) else {
            return;
        };
        let slot = self.roster.index_of_user(&chat.from).or_else(|| {
            self.roster
                .entries()
                .iter()
                .position(|(_, info)| info.player_name == chat.player_name)
                .and_then(|i| u8::try_from(i).ok())
        });
        self.emit(GuestEvent::Chat {
            slot,
            message: chat,
        });
    }

    async fn signal(&mut self, signal: IncomingSignal) {
        if self.host_sid.as_ref().is_some_and(|h| *h != signal.sender) {
            warn!(sender = %signal.sender, "Ignoring a WebRTC signal that isn't from the Host");
            return;
        }
        if let Some(offer) = signal.offer {
            info!(sender = %signal.sender, "Received WebRTC offer from host");
            self.host_sid = Some(signal.sender.clone());
            self.link.offered(Instant::now());
            if let Err(err) = self.answer(signal.sender, offer).await {
                warn!(error = %err, "Could not answer the Host's offer");
                self.link.failed(Instant::now());
            }
        } else if let Some(candidate) = signal.candidate {
            if candidate.is_stale(self.offer_id) {
                debug!("Ignoring a candidate of a replaced connection");
                return;
            }
            match &self.pc {
                Some(pc) if self.remote_desc_set => add_remote_ice_candidate(pc, candidate).await,
                _ => self.pending_candidates.push(candidate),
            }
        }
    }

    /// Replaces the WebRTC connection with one for this offer.
    async fn answer(&mut self, host: String, offer: SessionDescription) -> Result<()> {
        self.connection = self.connection.wrapping_add(1);
        self.offer_id = offer.offer_id;
        self.remote_desc_set = false;
        self.inputs = None;
        self.voice = None;
        if let Some(old) = self.pc.take() {
            tokio::spawn(close_connection(old));
        }

        let pc = self
            .api
            .new_peer_connection(self.rtc_config.clone())
            .await
            .map_err(|e| Error::Protocol(format!("create peer connection: {e}")))?;
        let pc = Arc::new(pc);
        self.pc = Some(Arc::clone(&pc));
        let internal = Internal {
            connection: self.connection,
            tx: self.internal_tx.clone(),
        };
        attach_guest_callbacks(
            &pc,
            host.clone(),
            offer.offer_id,
            self.media.clone(),
            internal,
        );

        let sdp = RTCSessionDescription::offer(offer.sdp)
            .map_err(|e| Error::Protocol(format!("parse remote offer SDP: {e}")))?;
        pc.set_remote_description(sdp)
            .await
            .map_err(|e| Error::Protocol(format!("set remote description: {e}")))?;
        self.remote_desc_set = true;
        // Those that arrived before the offer was applied.
        for candidate in self.pending_candidates.drain(..) {
            if candidate.is_stale(offer.offer_id) {
                continue;
            }
            add_remote_ice_candidate(&pc, candidate).await;
        }
        let answer = pc
            .create_answer(None)
            .await
            .map_err(|e| Error::Protocol(format!("create answer: {e}")))?;
        pc.set_local_description(answer.clone())
            .await
            .map_err(|e| Error::Protocol(format!("set local description: {e}")))?;
        self.signaling
            .send_signal(&OutgoingSignal::answer(host, answer.sdp).with_offer_id(offer.offer_id))
    }

    async fn close(mut self) {
        self.media.stop_flag.store(true, Ordering::Relaxed);
        if let Some(dc) = self.inputs.take().filter(|_| self.host_is_romp) {
            let goodbye = r#"{"type":"guest-left"}"#;
            let sent =
                tokio::time::timeout(Duration::from_millis(300), dc.send_text(goodbye.to_owned()));
            if matches!(sent.await, Ok(Ok(_))) {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }
        if let Some(pc) = self.pc.take() {
            close_connection(pc).await;
        }
        if self.online {
            if let Err(err) = self.signaling.leave_room().await {
                debug!(error = %err, "RomM did not confirm leaving the room");
            }
        }
    }
}

async fn close_connection(pc: Arc<RTCPeerConnection>) {
    match tokio::time::timeout(CLOSE_TIMEOUT, pc.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(error = %err, "Closing the WebRTC connection"),
        Err(_) => warn!("The WebRTC connection took too long to close"),
    }
}

fn attach_guest_callbacks(
    pc: &Arc<RTCPeerConnection>,
    host_sid: String,
    offer_id: Option<u32>,
    media: MediaOut,
    internal: Internal,
) {
    // Outgoing ICE candidates -> Host
    {
        let internal = internal.clone();
        pc.on_ice_candidate(Box::new(move |cand: Option<RTCIceCandidate>| {
            if let Some(Ok(json)) = cand.map(|c| c.to_json()) {
                internal.send(InternalMsg::SignalOut(OutgoingSignal::candidate(
                    host_sid.clone(),
                    IceCandidate {
                        candidate: json.candidate,
                        sdp_mid: json.sdp_mid,
                        sdp_mline_index: json.sdp_mline_index,
                        username_fragment: json.username_fragment,
                        offer_id,
                    },
                )));
            }
            Box::pin(async {})
        }));
    }

    // Connection state notifications
    {
        let internal = internal.clone();
        pc.on_peer_connection_state_change(Box::new(move |state: RTCPeerConnectionState| {
            info!(state = %state, "Guest WebRTC peer connection state");
            internal.send(InternalMsg::ConnectionState(state));
            Box::pin(async {})
        }));
    }

    // Incoming "inputs" and "voice" DataChannels created by Host
    pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
        attach_channel(&dc, &internal);
        Box::pin(async {})
    }));

    // Incoming H.264 video & Opus audio tracks
    {
        let pc_weak = Arc::downgrade(pc);
        pc.on_track(Box::new(
            move |track: Arc<TrackRemote>, _receiver, _transceiver| {
                let media = media.clone();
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
                            media.stop_flag,
                            media.video,
                        ));
                    } else if mime.contains("opus") {
                        // Ignore the dedicated browser voice track; RomP Guest uses the `"voice"` DataChannel.
                        if track.stream_id() == "romp-voice" || track.id() == "voice" {
                            debug!(
                                "Ignoring voice RTP track on RomP Guest (using voice DataChannel)"
                            );
                        } else {
                            tokio::spawn(run_audio_track_reader(
                                track,
                                media.stop_flag,
                                media.audio,
                            ));
                        }
                    } else {
                        warn!(mime = %mime, "Unsupported remote track codec in guest mode");
                    }
                })
            },
        ));
    }
}

fn attach_channel(dc: &Arc<RTCDataChannel>, internal: &Internal) {
    let is_voice = match dc.label() {
        "voice" => true,
        "inputs" => false,
        other => {
            debug!(label = %other, "Ignoring an unknown DataChannel");
            return;
        }
    };
    {
        let dc_open = Arc::clone(dc);
        let internal = internal.clone();
        dc.on_open(Box::new(move || {
            internal.send(if is_voice {
                InternalMsg::VoiceOpen(dc_open)
            } else {
                InternalMsg::InputsOpen(dc_open)
            });
            Box::pin(async {})
        }));
    }
    if !is_voice {
        let internal = internal.clone();
        dc.on_close(Box::new(move || {
            internal.send(InternalMsg::InputsClosed);
            Box::pin(async {})
        }));
    }
    let internal = internal.clone();
    dc.on_message(Box::new(move |msg: WebRtcDcMsg| {
        if is_voice {
            if let Some((slot, opus)) = msg.data.split_first().filter(|(_, o)| !o.is_empty()) {
                internal.send(InternalMsg::VoiceReceived(*slot, opus.to_vec()));
            }
        } else if let Ok(msg) = serde_json::from_slice(&msg.data) {
            internal.send(InternalMsg::Control(msg));
        }
        Box::pin(async {})
    }));
}

async fn run_video_track_reader(
    track: Arc<TrackRemote>,
    pc_weak: std::sync::Weak<RTCPeerConnection>,
    stop_flag: Arc<AtomicBool>,
    latest_video: Arc<Mutex<Option<DecodedVideoFrame>>>,
) {
    let media_ssrc = track.ssrc();
    let got_first_frame = Arc::new(AtomicBool::new(false));
    let (au_tx, au_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);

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
                let au = match au_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(au) => au,
                    Err(RecvTimeoutError::Timeout) => continue,
                    // The track ended, as when the connection is replaced.
                    Err(RecvTimeoutError::Disconnected) => break,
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

    let mut receiver = VideoReceiver::new(Instant::now());
    // The first keyframe is already being requested, above.
    let mut last_request = Instant::now();
    let rt = tokio::runtime::Handle::current();

    while !stop_flag.load(Ordering::Relaxed) {
        let Ok((rtp, _attrs)) = track.read_rtp().await else {
            break;
        };
        let now = Instant::now();
        for unit in receiver.push(rtp, now) {
            match au_tx.try_send(unit) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    debug!("The video decoder is behind; waiting for a keyframe");
                    receiver.unit_dropped(now);
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        if receiver.needs_keyframe() && last_request.elapsed() >= KEYFRAME_REQUEST_INTERVAL {
            last_request = now;
            send_pli(&rt, &pc_weak, media_ssrc);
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
    crate::install_crypto_provider();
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
