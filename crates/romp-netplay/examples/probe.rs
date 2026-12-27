//! Manual CLI probe to verify RomM Netplay signaling live without hardcoding any server details.
//!
//! Environment variables:
//!   ROMM_URL        Base URL of the RomM server (e.g. https://romm.example:8443)
//!   ROMM_TOKEN      Optional RomM client token (rmm_...)
//!   ROMM_USER       Optional RomM username (used with ROMM_PASS to obtain a session cookie)
//!   ROMM_PASS       Optional RomM password
//!
//! Commands:
//!   cargo run -p romp-netplay --example probe -- list <game_id>
//!   cargo run -p romp-netplay --example probe -- host <game_id> <room_name> <player_name> [password]
//!   cargo run -p romp-netplay --example probe -- join <game_id> <session_id> <player_name> [password]

use romp_netplay::{
    new_uuid_v4, NetplayAuth, RestClient, RoomExtra, RoomRequest, SignalingClient, SignalingEvent,
};
use std::env;
use url::Url;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        std::process::exit(2);
    };

    let base_raw = env::var("ROMM_URL").map_err(|_| "ROMM_URL environment variable is required")?;
    let base = Url::parse(&base_raw)?;
    let auth = resolve_auth(&base).await?;

    match cmd {
        "list" => {
            let game_id: i64 = args.get(1).ok_or("missing <game_id>")?.parse()?;
            let rest = RestClient::new(base, auth)?;
            let rooms = rest.list_rooms(game_id).await?;
            if rooms.is_empty() {
                println!("No open rooms for game_id={game_id}.");
            } else {
                for (session_id, room) in rooms {
                    println!(
                        "session_id={session_id} name={:?} host={:?} players={}/{} password={}",
                        room.room_name, room.player_name, room.current, room.max, room.has_password
                    );
                }
            }
        }
        "host" => {
            let game_id: i64 = args.get(1).ok_or("missing <game_id>")?.parse()?;
            let room_name = args.get(2).ok_or("missing <room_name>")?.clone();
            let player_name = args.get(3).ok_or("missing <player_name>")?.clone();
            let password = args.get(4).cloned().filter(|p| !p.is_empty());

            let session_id = new_uuid_v4();
            let user_id = new_uuid_v4();
            let domain = base.host_str().map(str::to_string);

            let (client, mut events) = SignalingClient::connect(&base, &auth).await?;
            println!(
                "Connected to /netplay/socket.io as socketId={}",
                client.socket_id()
            );

            client
                .open_room(&RoomRequest {
                    extra: RoomExtra {
                        sessionid: session_id.clone(),
                        userid: user_id,
                        domain,
                        game_id,
                        room_name: room_name.clone(),
                        player_name,
                    },
                    max_players: Some(4),
                    password,
                })
                .await?;
            println!(
                "Room opened! session_id={session_id} room_name={room_name:?} game_id={game_id}"
            );
            println!("Waiting for peers (Ctrl+C to leave and close room)...");

            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        let _ = client.leave_room().await;
                        println!("Left room.");
                        break;
                    }
                    ev = events.recv() => {
                        match ev {
                            Some(SignalingEvent::UsersUpdated(roster)) => {
                                println!("Users updated ({}):", roster.len());
                                for (idx, (uid, info)) in roster.entries().iter().enumerate() {
                                    println!("  P{} uid={uid} sid={} name={:?}", idx + 1, info.socket_id, info.player_name);
                                }
                            }
                            Some(SignalingEvent::WebRtcSignal(sig)) => {
                                println!("WebRTC signal from {}: offer={} answer={} candidate={} renegotiate={}",
                                    sig.sender,
                                    sig.offer.is_some(),
                                    sig.answer.is_some(),
                                    sig.candidate.is_some(),
                                    sig.request_renegotiate,
                                );
                            }
                            Some(SignalingEvent::DataMessage(msg)) => {
                                println!("Data message: {msg}");
                            }
                            Some(SignalingEvent::Disconnected) | None => {
                                println!("Disconnected from signaling server.");
                                break;
                            }
                        }
                    }
                }
            }
        }
        "join" => {
            let game_id: i64 = args.get(1).ok_or("missing <game_id>")?.parse()?;
            let session_id = args.get(2).ok_or("missing <session_id>")?.clone();
            let player_name = args.get(3).ok_or("missing <player_name>")?.clone();
            let password = args.get(4).cloned().filter(|p| !p.is_empty());

            let user_id = new_uuid_v4();
            let domain = base.host_str().map(str::to_string);

            let (client, mut events) = SignalingClient::connect(&base, &auth).await?;
            println!("Connected as socketId={}", client.socket_id());

            let roster = client
                .join_room(&RoomRequest {
                    extra: RoomExtra {
                        sessionid: session_id.clone(),
                        userid: user_id,
                        domain,
                        game_id,
                        room_name: String::new(),
                        player_name,
                    },
                    max_players: None,
                    password,
                })
                .await?;
            println!("Joined room {session_id}! Players ({}):", roster.len());
            for (idx, (uid, info)) in roster.entries().iter().enumerate() {
                println!(
                    "  P{} uid={uid} sid={} name={:?}",
                    idx + 1,
                    info.socket_id,
                    info.player_name
                );
            }
            println!("Listening for signaling events (Ctrl+C to leave)...");
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        let _ = client.leave_room().await;
                        println!("Left room.");
                        break;
                    }
                    ev = events.recv() => {
                        match ev {
                            Some(other) => println!("Event: {other:?}"),
                            None => break,
                        }
                    }
                }
            }
        }
        _ => {
            print_usage();
            std::process::exit(2);
        }
    }

    Ok(())
}

async fn resolve_auth(base: &Url) -> Result<NetplayAuth, Box<dyn std::error::Error>> {
    let token = env::var("ROMM_TOKEN").ok().filter(|v| !v.is_empty());
    let cookie = match (
        env::var("ROMM_USER").ok().filter(|v| !v.is_empty()),
        env::var("ROMM_PASS").ok().filter(|v| !v.is_empty()),
    ) {
        (Some(user), Some(pass)) => {
            Some(RestClient::login_session_cookie(base, &user, &pass).await?)
        }
        _ => None,
    };
    Ok(match (token, cookie) {
        (Some(token), Some(cookie)) => NetplayAuth::Both { token, cookie },
        (Some(token), None) => NetplayAuth::BearerToken(token),
        (None, Some(cookie)) => NetplayAuth::SessionCookie(cookie),
        (None, None) => NetplayAuth::Anonymous,
    })
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  ROMM_URL=... cargo run -p romp-netplay --example probe -- list <game_id>");
    eprintln!("  ROMM_URL=... cargo run -p romp-netplay --example probe -- host <game_id> <room_name> <player_name> [password]");
    eprintln!("  ROMM_URL=... cargo run -p romp-netplay --example probe -- join <game_id> <session_id> <player_name> [password]");
}
