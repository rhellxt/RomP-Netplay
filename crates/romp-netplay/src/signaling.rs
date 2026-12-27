//! Pure-WebSocket Socket.IO 5 client for RomM's `/netplay/socket.io` endpoint.

use crate::error::{Error, Result};
use crate::protocol::{IncomingSignal, OutgoingSignal, PlayerRoster, RoomRequest};
use crate::rest::{normalize_base_url, NetplayAuth};
use crate::socketio::{self, Frame};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, COOKIE};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ACK_TIMEOUT: Duration = Duration::from_secs(15);
const LEAVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Events pushed from RomM's `/netplay/socket.io` server to the client.
#[derive(Debug, Clone, PartialEq)]
pub enum SignalingEvent {
    UsersUpdated(PlayerRoster),
    WebRtcSignal(IncomingSignal),
    DataMessage(Value),
    Disconnected,
}

/// Builds the pure-WebSocket Engine.IO 4 URL for RomM's `/netplay/socket.io` server.
pub fn socket_url(base: &Url) -> Result<Url> {
    let mut url = normalize_base_url(base)
        .join("netplay/socket.io/")
        .map_err(|e| Error::InvalidUrl(e.to_string()))?;
    let scheme = match base.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => return Err(Error::InvalidUrl(format!("unsupported scheme: {other}"))),
    };
    url.set_scheme(scheme)
        .map_err(|()| Error::InvalidUrl("could not set websocket scheme".into()))?;
    url.set_query(Some("EIO=4&transport=websocket"));
    Ok(url)
}

fn quiet_limit(open: &Value) -> Duration {
    let ms = |key: &str, default: u64| open[key].as_u64().unwrap_or(default);
    Duration::from_millis(ms("pingInterval", 25_000) + ms("pingTimeout", 60_000))
}

fn tls_config() -> Result<rustls::ClientConfig> {
    use rustls_platform_verifier::ConfigVerifierExt;
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    rustls::ClientConfig::with_platform_verifier()
        .map_err(|e| Error::WebSocket(format!("no usable system certificates: {e}")))
}

/// Only `wss` needs the system's certificates: a plain `ws` server works without any installed.
fn connector(url: &Url) -> Result<tokio_tungstenite::Connector> {
    if url.scheme() == "wss" {
        Ok(tokio_tungstenite::Connector::Rustls(
            Arc::new(tls_config()?),
        ))
    } else {
        Ok(tokio_tungstenite::Connector::Plain)
    }
}

struct AckPayload {
    args: Vec<Value>,
    raw_body: String,
}

type PendingAcks = Arc<Mutex<HashMap<u64, oneshot::Sender<AckPayload>>>>;

/// Live connection to RomM's `/netplay/socket.io` broker.
///
/// Dropping the client closes the background WebSocket task.
pub struct SignalingClient {
    socket_id: String,
    outbound: mpsc::UnboundedSender<String>,
    pending_acks: PendingAcks,
    next_ack_id: AtomicU64,
    task: tokio::task::AbortHandle,
}

impl Drop for SignalingClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SignalingClient {
    /// Connects to `/netplay/socket.io/?EIO=4&transport=websocket` and completes the
    /// Engine.IO 4 + Socket.IO 5 root-namespace handshake.
    pub async fn connect(
        base: &Url,
        auth: &NetplayAuth,
    ) -> Result<(Self, mpsc::UnboundedReceiver<SignalingEvent>)> {
        let url = socket_url(base)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;

        if let Some(token) = auth.bearer_token() {
            let val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| Error::Unauthorized(e.to_string()))?;
            request.headers_mut().insert(AUTHORIZATION, val);
        }
        if let Some(cookie) = auth.cookie_header() {
            let val =
                HeaderValue::from_str(cookie).map_err(|e| Error::Unauthorized(e.to_string()))?;
            request.headers_mut().insert(COOKIE, val);
        }

        let connector = connector(&url)?;
        let (mut ws, _) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector)),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|e| Error::WebSocket(e.to_string()))?;

        // Step 1: Receive Engine.IO Open (`0{...}`).
        let open_payload = tokio::time::timeout(CONNECT_TIMEOUT, async {
            while let Some(msg) = ws.next().await {
                let msg = msg.map_err(|e| Error::WebSocket(e.to_string()))?;
                if let Message::Text(text) = msg {
                    if let Frame::Open(open) = socketio::parse(&text) {
                        return Ok(open);
                    }
                }
            }
            Err(Error::Closed)
        })
        .await
        .map_err(|_| Error::Timeout)??;

        let quiet = quiet_limit(&open_payload);

        // Step 2: Send Socket.IO Connect on root namespace `/` (attaching token if available).
        let connect_auth = auth.bearer_token().map(|t| json!({ "token": t }));
        let connect_frame = socketio::connect("/", connect_auth.as_ref());
        ws.send(Message::text(connect_frame))
            .await
            .map_err(|e| Error::WebSocket(e.to_string()))?;

        // Step 3: Wait for Socket.IO Connected (`40{"sid":"..."}`) or ConnectError (`44...`).
        let socket_id = tokio::time::timeout(CONNECT_TIMEOUT, async {
            while let Some(msg) = ws.next().await {
                let msg = msg.map_err(|e| Error::WebSocket(e.to_string()))?;
                let Message::Text(text) = msg else {
                    continue;
                };
                match socketio::parse(&text) {
                    Frame::Ping => {
                        ws.send(Message::text(socketio::PONG))
                            .await
                            .map_err(|e| Error::WebSocket(e.to_string()))?;
                    }
                    Frame::Connected { namespace, sid } if namespace == "/" => {
                        return Ok(sid.unwrap_or_default());
                    }
                    Frame::ConnectError { message, .. } => {
                        return Err(Error::Unauthorized(message));
                    }
                    Frame::Close | Frame::Disconnected { .. } => {
                        return Err(Error::Closed);
                    }
                    _ => {}
                }
            }
            Err(Error::Closed)
        })
        .await
        .map_err(|_| Error::Timeout)??;

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<SignalingEvent>();
        let pending_acks: PendingAcks = Arc::new(Mutex::new(HashMap::new()));
        let reader_acks = Arc::clone(&pending_acks);

        let handle = tokio::spawn(async move {
            let (mut sink, mut stream) = ws.split();
            let mut deadline = tokio::time::Instant::now() + quiet;

            loop {
                tokio::select! {
                    maybe_out = out_rx.recv() => {
                        let Some(frame) = maybe_out else {
                            break;
                        };
                        if sink.send(Message::text(frame)).await.is_err() {
                            break;
                        }
                    }
                    maybe_in = tokio::time::timeout_at(deadline, stream.next()) => {
                        let Ok(Some(Ok(msg))) = maybe_in else {
                            break;
                        };
                        deadline = tokio::time::Instant::now() + quiet;
                        let Message::Text(text) = msg else {
                            continue;
                        };
                        match socketio::parse(&text) {
                            Frame::Ping => {
                                if sink.send(Message::text(socketio::PONG)).await.is_err() {
                                    break;
                                }
                            }
                            Frame::Ack {
                                ack_id,
                                args,
                                raw_body,
                                ..
                            } => {
                                if let Some(tx) = reader_acks.lock().await.remove(&ack_id) {
                                    let _ = tx.send(AckPayload { args, raw_body });
                                }
                            }
                            Frame::Event {
                                name,
                                args,
                                raw_body,
                                ..
                            } => {
                                handle_event(&name, args, &raw_body, &ev_tx);
                            }
                            Frame::Close | Frame::Disconnected { .. } => {
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }

            // Fail any in-flight ack waiters when the socket closes.
            reader_acks.lock().await.clear();
            let _ = ev_tx.send(SignalingEvent::Disconnected);
        });

        Ok((
            Self {
                socket_id,
                outbound: out_tx,
                pending_acks,
                next_ack_id: AtomicU64::new(1),
                task: handle.abort_handle(),
            },
            ev_rx,
        ))
    }

    /// The Socket.IO session ID (`socketId`) assigned by RomM for this connection.
    pub fn socket_id(&self) -> &str {
        &self.socket_id
    }

    /// Creates and hosts a netplay room (`open-room`).
    pub async fn open_room(&self, req: &RoomRequest) -> Result<()> {
        let payload = serde_json::to_value(req).map_err(|e| Error::Protocol(e.to_string()))?;
        let ack = self.emit_with_ack("open-room", Some(&payload)).await?;
        match ack.args.first() {
            None | Some(Value::Null) => Ok(()),
            Some(Value::String(err)) => Err(Error::RoomRejected(err.clone())),
            Some(other) => Err(Error::Protocol(format!(
                "unexpected open-room ack: {other}"
            ))),
        }
    }

    /// Joins an existing netplay room (`join-room`) and returns the current player roster
    /// preserving the server's key insertion order (`0` = P1, `1` = P2, ...).
    pub async fn join_room(&self, req: &RoomRequest) -> Result<PlayerRoster> {
        let payload = serde_json::to_value(req).map_err(|e| Error::Protocol(e.to_string()))?;
        let ack = self.emit_with_ack("join-room", Some(&payload)).await?;
        match ack.args.first() {
            Some(Value::Null) => {
                let (_, roster): (Option<String>, PlayerRoster) =
                    serde_json::from_str(&ack.raw_body)
                        .map_err(|e| Error::Decode(format!("invalid join-room roster: {e}")))?;
                Ok(roster)
            }
            Some(Value::String(err)) => Err(Error::RoomRejected(err.clone())),
            _ => Err(Error::Protocol(format!(
                "unexpected join-room ack: {:?}",
                ack.args
            ))),
        }
    }

    /// Leaves the current room (`leave-room`) and waits briefly for RomM to confirm it.
    ///
    /// Dropping the client right after queueing the message would close the socket before it is
    /// written, leaving the room to RomM's disconnect handling.
    pub async fn leave_room(&self) -> Result<()> {
        tokio::time::timeout(LEAVE_TIMEOUT, self.emit_with_ack("leave-room", None))
            .await
            .map_err(|_| Error::Timeout)?
            .map(|_| ())
    }

    /// Sends a WebRTC SDP offer/answer, ICE candidate, or renegotiation request (`webrtc-signal`).
    pub fn send_signal(&self, signal: &OutgoingSignal) -> Result<()> {
        let payload = serde_json::to_value(signal).map_err(|e| Error::Protocol(e.to_string()))?;
        self.emit("webrtc-signal", Some(&payload))
    }

    /// Broadcasts a `data-message` payload to the rest of the room (e.g. pause/play/restart/chat).
    pub fn send_data_message(&self, data: &Value) -> Result<()> {
        self.emit("data-message", Some(data))
    }

    fn emit(&self, event: &str, payload: Option<&Value>) -> Result<()> {
        let frame = socketio::emit(event, payload, None);
        self.outbound.send(frame).map_err(|_| Error::Closed)
    }

    async fn emit_with_ack(&self, event: &str, payload: Option<&Value>) -> Result<AckPayload> {
        let ack_id = self.next_ack_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_acks.lock().await.insert(ack_id, tx);

        let frame = socketio::emit(event, payload, Some(ack_id));
        if self.outbound.send(frame).is_err() {
            self.pending_acks.lock().await.remove(&ack_id);
            return Err(Error::Closed);
        }

        match tokio::time::timeout(ACK_TIMEOUT, rx).await {
            Ok(Ok(args)) => Ok(args),
            Ok(Err(_)) => Err(Error::Closed),
            Err(_) => {
                self.pending_acks.lock().await.remove(&ack_id);
                Err(Error::Timeout)
            }
        }
    }
}

fn handle_event(
    name: &str,
    args: Vec<Value>,
    raw_body: &str,
    ev_tx: &mpsc::UnboundedSender<SignalingEvent>,
) {
    let first = args.into_iter().next().unwrap_or(Value::Null);
    match name {
        "users-updated" => match serde_json::from_str::<(String, PlayerRoster)>(raw_body) {
            Ok((_, roster)) => {
                let _ = ev_tx.send(SignalingEvent::UsersUpdated(roster));
            }
            Err(err) => {
                tracing::warn!("ignoring malformed users-updated payload ({err}): {raw_body}");
            }
        },
        "webrtc-signal" => match serde_json::from_value::<IncomingSignal>(first.clone()) {
            Ok(signal) => {
                let _ = ev_tx.send(SignalingEvent::WebRtcSignal(signal));
            }
            Err(err) => {
                tracing::warn!("ignoring malformed webrtc-signal ({err}): {first}");
            }
        },
        "data-message" => {
            let _ = ev_tx.send(SignalingEvent::DataMessage(first));
        }
        other => {
            tracing::debug!("ignoring netplay event {other}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::RoomExtra;

    const OPEN: &str = r#"0{"sid":"eio-1","pingInterval":25000,"pingTimeout":60000}"#;

    #[test]
    fn builds_pure_websocket_netplay_url() {
        let url = |base: &str| socket_url(&Url::parse(base).unwrap()).unwrap().to_string();
        assert_eq!(
            url("http://romm.home/"),
            "ws://romm.home/netplay/socket.io/?EIO=4&transport=websocket"
        );
        assert_eq!(
            url("https://romm.example:8443/sub"),
            "wss://romm.example:8443/sub/netplay/socket.io/?EIO=4&transport=websocket"
        );
    }

    #[tokio::test]
    async fn open_room_receives_ack_and_users_updated_and_signals() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(OPEN)).await.unwrap();

            let connect = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(connect.as_str(), r#"40{"token":"rmm_tok"}"#);
            ws.send(Message::text(r#"40{"sid":"host-sid"}"#))
                .await
                .unwrap();

            // Expect open-room with ack id 1.
            let open_room = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(open_room.starts_with(r#"421["open-room","#), "{open_room}");
            ws.send(Message::text("431[null]")).await.unwrap();

            // Push users-updated with "z-host" before "a-guest" to verify wire order preservation.
            ws.send(Message::text(
                r#"42["users-updated",{"z-host":{"socketId":"host-sid","player_name":"Host","userid":"z-host","playerId":null},"a-guest":{"socketId":"guest-sid","player_name":"Guest","userid":"a-guest","playerId":null}}]"#,
            ))
            .await
            .unwrap();
            ws.send(Message::text(
                r#"42["webrtc-signal",{"sender":"guest-sid","answer":{"type":"answer","sdp":"v=0"}}]"#,
            ))
            .await
            .unwrap();

            // Expect ping/pong to work.
            ws.send(Message::text("2")).await.unwrap();
            let pong = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(pong.as_str(), "3");

            // Expect outgoing offer signal.
            let offer = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(offer.contains(r#""target":"guest-sid""#), "{offer}");
        });

        let auth = NetplayAuth::Both {
            token: "rmm_tok".into(),
            cookie: "romm_session=abc".into(),
        };
        let (client, mut events) = SignalingClient::connect(&base, &auth).await.unwrap();
        assert_eq!(client.socket_id(), "host-sid");

        client
            .open_room(&RoomRequest {
                extra: RoomExtra {
                    sessionid: "sess-1".into(),
                    userid: "u1".into(),
                    domain: Some("romm.local".into()),
                    game_id: 99,
                    room_name: "SNES Test".into(),
                    player_name: "Host".into(),
                },
                max_players: Some(4),
                password: None,
            })
            .await
            .unwrap();

        let SignalingEvent::UsersUpdated(roster) = events.recv().await.unwrap() else {
            panic!("expected UsersUpdated");
        };
        assert_eq!(roster.len(), 2);
        assert_eq!(roster.index_of_socket("host-sid"), Some(0));
        assert_eq!(roster.index_of_socket("guest-sid"), Some(1));

        let SignalingEvent::WebRtcSignal(sig) = events.recv().await.unwrap() else {
            panic!("expected WebRtcSignal");
        };
        assert_eq!(sig.sender, "guest-sid");
        assert_eq!(sig.answer.unwrap().sdp, "v=0");

        client
            .send_signal(&OutgoingSignal::offer("guest-sid", "v=0-offer"))
            .unwrap();

        server.await.unwrap();
    }

    #[test]
    fn plain_websocket_needs_no_certificates() {
        let url = Url::parse("ws://romm.home/").unwrap();
        assert!(matches!(
            connector(&url),
            Ok(tokio_tungstenite::Connector::Plain)
        ));
    }

    #[tokio::test]
    async fn leave_room_reaches_the_server_before_the_client_is_dropped() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(OPEN)).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::text(r#"40{"sid":"s1"}"#)).await.unwrap();
            let leave = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(leave.as_str(), r#"421["leave-room"]"#);
            ws.send(Message::text("431[]")).await.unwrap();
        });
        let (client, _events) = SignalingClient::connect(&base, &NetplayAuth::Anonymous)
            .await
            .unwrap();
        client.leave_room().await.unwrap();
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn open_room_surfaces_server_rejection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();

        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(OPEN)).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::text(r#"40{"sid":"s1"}"#)).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::text(
                r#"431["Not authorized to open a room for this game"]"#,
            ))
            .await
            .unwrap();
        });

        let (client, _events) = SignalingClient::connect(&base, &NetplayAuth::Anonymous)
            .await
            .unwrap();
        let err = client
            .open_room(&RoomRequest {
                extra: RoomExtra {
                    sessionid: "sess-1".into(),
                    userid: "u1".into(),
                    domain: None,
                    game_id: 1,
                    room_name: "Test".into(),
                    player_name: "Host".into(),
                },
                max_players: Some(2),
                password: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, Error::RoomRejected(msg) if msg.contains("Not authorized")));
    }

    #[tokio::test]
    async fn join_room_returns_roster_in_wire_order() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();

        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::text(OPEN)).await.unwrap();
            let _ = ws.next().await;
            ws.send(Message::text(r#"40{"sid":"guest-sid"}"#))
                .await
                .unwrap();
            let join = ws.next().await.unwrap().unwrap().into_text().unwrap();
            assert!(join.starts_with(r#"421["join-room","#), "{join}");
            ws.send(Message::text(
                r#"431[null,{"z-host":{"socketId":"host-sid","player_name":"Host","userid":"z-host","playerId":null},"a-guest":{"socketId":"guest-sid","player_name":"Guest","userid":"a-guest","playerId":null}}]"#,
            ))
            .await
            .unwrap();
        });

        let (client, _events) = SignalingClient::connect(&base, &NetplayAuth::Anonymous)
            .await
            .unwrap();
        let roster = client
            .join_room(&RoomRequest {
                extra: RoomExtra {
                    sessionid: "room-1".into(),
                    userid: "a-guest".into(),
                    domain: None,
                    game_id: 7,
                    room_name: String::new(),
                    player_name: "Guest".into(),
                },
                max_players: None,
                password: Some("secret".into()),
            })
            .await
            .unwrap();
        assert_eq!(roster.index_of_user("z-host"), Some(0));
        assert_eq!(roster.index_of_user("a-guest"), Some(1));
    }
}
