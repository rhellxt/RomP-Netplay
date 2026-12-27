//! Whole rooms: a real Host and real Guests over WebRTC, through a stand-in for RomM's
//! `netplay.py` whose connections can be cut.

use futures_util::{SinkExt, StreamExt};
use romp_netplay::{
    GuestConfig, GuestEvent, HostConfig, HostEvent, IceServer, IceUrls, NetplayAuth, NetplayGuest,
    NetplayHost, StreamQuality,
};
use romp_proto::audio::AudioReader;
use romp_proto::msg::PadState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::Message;
use url::Url;

const PATIENCE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct RoomState {
    session_id: String,
    /// In order of arrival, like RomM's.
    players: Vec<(String, Value)>,
    sockets: HashMap<String, UnboundedSender<Option<String>>>,
    /// WebRTC signals sent to anyone wait until this time, still in order.
    slow_until: Option<Instant>,
}

impl RoomState {
    fn announce(&self) {
        // Built by hand: the order of the keys is what matters.
        let body: Vec<String> = self
            .players
            .iter()
            .map(|(id, info)| format!("{}:{info}", json!(id)))
            .collect();
        let frame = format!("42[\"users-updated\",{{{}}}]", body.join(","));
        for (_, info) in &self.players {
            self.send(info["socketId"].as_str().unwrap(), frame.clone());
        }
    }

    fn send(&self, sid: &str, frame: String) {
        if let Some(tx) = self.sockets.get(sid) {
            let _ = tx.send(Some(frame));
        }
    }

    fn leave(&mut self, sid: &str) {
        let before = self.players.len();
        self.players.retain(|(_, info)| info["socketId"] != sid);
        if self.players.len() != before {
            self.announce();
        }
    }
}

/// RomM's side.
struct Romm {
    url: Url,
    state: Arc<Mutex<RoomState>>,
}

impl Romm {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let state: Arc<Mutex<RoomState>> = Arc::default();
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            let mut count = 0;
            while let Ok((tcp, _)) = listener.accept().await {
                count += 1;
                tokio::spawn(serve(tcp, format!("sid-{count}"), Arc::clone(&shared)));
            }
        });
        Self { url, state }
    }

    /// Closes the connection of the player in this position, as a proxy or a bad network would.
    fn cut(&self, position: usize) {
        let state = self.state.lock().unwrap();
        let sid = state.players[position].1["socketId"].as_str().unwrap();
        let _ = state.sockets[sid].send(None);
    }

    /// RomM restarts: everyone is disconnected at once.
    fn cut_everyone(&self) {
        let mut state = self.state.lock().unwrap();
        state.players.clear();
        for tx in state.sockets.values() {
            let _ = tx.send(None);
        }
    }

    fn session_id(&self) -> String {
        self.state.lock().unwrap().session_id.clone()
    }
}

async fn serve(tcp: tokio::net::TcpStream, sid: String, state: Arc<Mutex<RoomState>>) {
    let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Option<String>>();
    state.lock().unwrap().sockets.insert(sid.clone(), tx);
    sink.send(Message::text(
        r#"0{"pingInterval":25000,"pingTimeout":60000}"#,
    ))
    .await
    .unwrap();
    let delays = Arc::clone(&state);
    let mut writer = tokio::spawn(async move {
        while let Some(Some(frame)) = rx.recv().await {
            let until = delays.lock().unwrap().slow_until;
            if let Some(until) = until.filter(|_| frame.contains("webrtc-signal")) {
                tokio::time::sleep_until(until.into()).await;
            }
            if sink.send(Message::text(frame)).await.is_err() {
                break;
            }
        }
    });
    loop {
        tokio::select! {
            _ = &mut writer => break,
            msg = stream.next() => {
                let Some(Ok(Message::Text(text))) = msg else { break };
                if text.starts_with("40") {
                    let reply = format!("40{{\"sid\":\"{sid}\"}}");
                    state.lock().unwrap().send(&sid, reply);
                } else if let Some(packet) = text.strip_prefix("42") {
                    handle(packet, &sid, &state);
                }
            }
        }
    }
    writer.abort();
    let mut state = state.lock().unwrap();
    state.sockets.remove(&sid);
    state.leave(&sid);
}

fn handle(packet: &str, sid: &str, shared: &Arc<Mutex<RoomState>>) {
    let digits = packet.bytes().take_while(u8::is_ascii_digit).count();
    let (ack, body) = packet.split_at(digits);
    let args: Value = serde_json::from_str(body).unwrap();
    let data = &args[1];
    let mut state = shared.lock().unwrap();
    match args[0].as_str().unwrap() {
        event @ ("open-room" | "join-room") => {
            let extra = &data["extra"];
            state.session_id = extra["sessionid"].as_str().unwrap().to_owned();
            let user = extra["userid"].as_str().unwrap().to_owned();
            let info = json!({ "socketId": sid, "player_name": extra["player_name"] });
            state.players.push((user, info));
            let players: Vec<String> = state
                .players
                .iter()
                .map(|(id, info)| format!("{}:{info}", json!(id)))
                .collect();
            let reply = if event == "open-room" {
                format!("43{ack}[null]")
            } else {
                format!("43{ack}[null,{{{}}}]", players.join(","))
            };
            state.announce();
            state.send(sid, reply);
        }
        "leave-room" => {
            state.leave(sid);
            state.send(sid, format!("43{ack}[]"));
        }
        "webrtc-signal" => {
            let target = data["target"].as_str().unwrap().to_owned();
            let listed = |who: &str| state.players.iter().any(|(_, i)| i["socketId"] == who);
            if !listed(sid) || !listed(&target) {
                return;
            }
            let mut payload = data.clone();
            payload.as_object_mut().unwrap().remove("target");
            payload["sender"] = json!(sid);
            let frame = format!("42{}", json!(["webrtc-signal", payload]));
            state.send(&target, frame);
        }
        _ => {}
    }
}

/// Never asked for anything, and keeps the tests from going out to the internet.
fn no_ice_servers() -> Vec<IceServer> {
    vec![IceServer {
        urls: IceUrls::Single("stun:127.0.0.1:9".into()),
        username: None,
        credential: None,
    }]
}

struct Host {
    host: Arc<Mutex<NetplayHost>>,
    events: UnboundedReceiver<HostEvent>,
    drawing: Arc<AtomicBool>,
}

impl Host {
    async fn open(romm: &Romm) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "romp-room-test-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let audio = Arc::new(AudioReader::create(&name).unwrap());
        let (tx, events) = mpsc::unbounded_channel();
        let config = HostConfig {
            base_url: romm.url.clone(),
            auth: NetplayAuth::Anonymous,
            game_id: 1,
            room_name: "Test".into(),
            player_name: "Host".into(),
            max_players: 4,
            password: None,
            quality: StreamQuality::Low,
            ice_servers: no_ice_servers(),
        };
        let host = NetplayHost::start(
            &tokio::runtime::Handle::current(),
            config,
            audio,
            move |e| {
                let _ = tx.send(e);
            },
        );
        let host = Arc::new(Mutex::new(host));
        let drawing = Arc::new(AtomicBool::new(true));
        let (game, on) = (Arc::downgrade(&host), Arc::clone(&drawing));
        std::thread::spawn(move || {
            let mut shade = 0u8;
            while let Some(host) = game.upgrade() {
                if on.load(Ordering::Relaxed) {
                    shade = shade.wrapping_add(3);
                    host.lock().unwrap().push_video_frame(
                        160,
                        144,
                        1.11,
                        &vec![shade; 160 * 144 * 4],
                    );
                }
                drop(host);
                std::thread::sleep(Duration::from_millis(33));
            }
        });
        let mut this = Self {
            host,
            events,
            drawing,
        };
        this.wait("the room to open", |e| {
            matches!(e, HostEvent::RoomOpened { .. })
        })
        .await;
        this
    }

    async fn wait(&mut self, what: &str, mut wanted: impl FnMut(&HostEvent) -> bool) -> HostEvent {
        let found = async {
            loop {
                let event = self.events.recv().await.expect("the Host ended");
                if wanted(&event) {
                    return event;
                }
            }
        };
        tokio::time::timeout(PATIENCE, found)
            .await
            .unwrap_or_else(|_| panic!("the Host waited for {what}"))
    }

    /// Waits for these buttons, and only on this port.
    async fn wait_buttons(&mut self, wanted_port: u8, buttons: u16) {
        self.wait(&format!("buttons {buttons:#x} on {wanted_port}"), |e| {
            let HostEvent::RemotePad { port, state } = e else {
                return false;
            };
            if state.buttons == buttons {
                assert_eq!(*port, wanted_port, "buttons {buttons:#x} on the wrong port");
            }
            state.buttons == buttons
        })
        .await;
    }
}

struct Guest {
    guest: NetplayGuest,
    events: UnboundedReceiver<GuestEvent>,
}

impl Guest {
    /// Joins and waits for the picture.
    async fn join(romm: &Romm, name: &str) -> Self {
        let config = GuestConfig {
            base_url: romm.url.clone(),
            auth: NetplayAuth::Anonymous,
            game_id: 1,
            session_id: romm.session_id(),
            room_name: "Test".into(),
            player_name: name.into(),
            password: None,
            ice_servers: no_ice_servers(),
        };
        let (guest, events) = NetplayGuest::start(&tokio::runtime::Handle::current(), config);
        let this = Self { guest, events };
        this.wait_picture().await;
        this
    }

    async fn wait_picture(&self) {
        self.guest.take_video_frame();
        let start = Instant::now();
        while self.guest.take_video_frame().is_none() {
            assert!(start.elapsed() < PATIENCE, "the Guest waited for a picture");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait(&mut self, what: &str, wanted: impl Fn(&GuestEvent) -> bool) {
        let found = async {
            loop {
                let event = self.events.recv().await.expect("the Guest ended");
                if wanted(&event) {
                    return;
                }
                assert!(
                    !matches!(event, GuestEvent::HostLeft | GuestEvent::Stopped),
                    "the Guest ended while waiting for {what}"
                );
            }
        };
        tokio::time::timeout(PATIENCE, found)
            .await
            .unwrap_or_else(|_| panic!("the Guest waited for {what}"));
    }

    fn hold(&self, buttons: u16) {
        self.guest.send_pad(PadState {
            buttons,
            ..Default::default()
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn guests_follow_romms_numbering_when_someone_leaves() {
    let romm = Romm::start().await;
    let mut host = Host::open(&romm).await;
    let second = Guest::join(&romm, "Second").await;
    let mut third = Guest::join(&romm, "Third").await;
    second.hold(0b01);
    host.wait_buttons(1, 0b01).await;
    third.hold(0b10);
    host.wait_buttons(2, 0b10).await;

    drop(second);
    third
        .wait("being the second player", |e| {
            matches!(
                e,
                GuestEvent::PlayersChanged {
                    player_index: Some(1),
                    ..
                }
            )
        })
        .await;
    host.wait(
        "the list without them",
        |e| matches!(e, HostEvent::PlayersChanged { remote_ports, .. } if *remote_ports == [1]),
    )
    .await;
    third.hold(0b110);
    host.wait_buttons(1, 0b110).await;

    let newcomer = Guest::join(&romm, "Newcomer").await;
    newcomer.hold(0b1000);
    host.wait_buttons(2, 0b1000).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_game_survives_losing_romm() {
    let romm = Romm::start().await;
    let mut host = Host::open(&romm).await;
    let mut guest = Guest::join(&romm, "Guest").await;

    romm.cut_everyone();
    guest
        .wait("the notice", |e| matches!(e, GuestEvent::RommLost))
        .await;
    host.wait("the notice", |e| matches!(e, HostEvent::RommLost))
        .await;
    guest.hold(0b101);
    host.wait_buttons(1, 0b101).await;
    guest.wait_picture().await;

    // With nobody left and no way for anyone to join, the room is over.
    drop(guest);
    host.wait("the end", |e| matches!(e, HostEvent::Error(_)))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_guest_or_the_host_can_lose_romm_alone() {
    let romm = Romm::start().await;
    let mut host = Host::open(&romm).await;
    let mut second = Guest::join(&romm, "Second").await;
    let mut third = Guest::join(&romm, "Third").await;

    romm.cut(1);
    second
        .wait("the notice", |e| matches!(e, GuestEvent::RommLost))
        .await;
    // RomM calls the third one P2 now, so the one it forgot takes the free port.
    second
        .wait("the new number", |e| {
            matches!(
                e,
                GuestEvent::PlayersChanged {
                    player_index: Some(2),
                    ..
                }
            )
        })
        .await;
    second.hold(0b01);
    host.wait_buttons(2, 0b01).await;
    third.hold(0b10);
    host.wait_buttons(1, 0b10).await;

    romm.cut(0);
    third
        .wait("the notice", |e| matches!(e, GuestEvent::RommLost))
        .await;
    third.hold(0b100);
    host.wait_buttons(1, 0b100).await;
    second.wait_picture().await;
    third.wait_picture().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_replaced_while_on_its_way_does_not_break_the_connection() {
    let romm = Romm::start().await;
    let mut host = Host::open(&romm).await;
    // Longer than a Guest waits before asking again: two offers arrive together.
    romm.state.lock().unwrap().slow_until = Some(Instant::now() + Duration::from_millis(3500));
    let start = Instant::now();
    let guest = Guest::join(&romm, "Guest").await;
    // A broken connection would only be replaced after 12 s.
    assert!(start.elapsed() < Duration::from_secs(10));
    guest.hold(0b1);
    host.wait_buttons(1, 0b1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn joining_a_paused_game_shows_its_last_picture() {
    let romm = Romm::start().await;
    let host = Host::open(&romm).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    host.drawing.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(100)).await;
    Guest::join(&romm, "Guest").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_room_ends_the_guests_at_once() {
    let romm = Romm::start().await;
    let host = Host::open(&romm).await;
    let mut guest = Guest::join(&romm, "Guest").await;
    host.host.lock().unwrap().stop();
    let start = Instant::now();
    guest
        .wait("the end", |e| matches!(e, GuestEvent::HostLeft))
        .await;
    assert!(start.elapsed() < Duration::from_secs(3));
}
