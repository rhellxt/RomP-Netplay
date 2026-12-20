//! Socket.IO 5 text frame codec over Engine.IO 4 WebSocket, including events and acks.

use serde_json::Value;

pub const PONG: &str = "3";

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// Engine.IO OPEN (`0{...}`).
    Open(Value),
    /// Engine.IO CLOSE (`1`).
    Close,
    /// Engine.IO PING (`2`).
    Ping,
    /// Socket.IO CONNECT (`40...`), carrying the Socket.IO `sid` if present.
    Connected {
        namespace: String,
        sid: Option<String>,
    },
    /// Socket.IO DISCONNECT (`41...`).
    Disconnected { namespace: String },
    /// Socket.IO CONNECT_ERROR (`44...`).
    ConnectError { namespace: String, message: String },
    /// Socket.IO EVENT (`42[ack_id][name, data...]`).
    Event {
        namespace: String,
        ack_id: Option<u64>,
        name: String,
        args: Vec<Value>,
        raw_body: String,
    },
    /// Socket.IO ACK (`43<ack_id>[args...]`).
    Ack {
        namespace: String,
        ack_id: u64,
        args: Vec<Value>,
        raw_body: String,
    },
    /// Any unrecognized or non-text packet.
    Other,
}

/// Encodes a Socket.IO CONNECT packet (`40`).
///
/// For the root namespace `"/"`, Socket.IO omits the namespace prefix and comma (`40` or `40{...}`).
pub fn connect(namespace: &str, auth: Option<&Value>) -> String {
    let prefix = if namespace == "/" || namespace.is_empty() {
        String::new()
    } else {
        format!("{namespace},")
    };
    match auth {
        Some(payload) => format!("40{prefix}{payload}"),
        None => format!("40{prefix}"),
    }
}

/// Encodes a Socket.IO EVENT packet (`42`) on the root namespace (`/`), optionally with an ack ID.
pub fn emit(event: &str, payload: Option<&Value>, ack_id: Option<u64>) -> String {
    let mut items = Vec::with_capacity(2);
    items.push(Value::String(event.to_string()));
    if let Some(data) = payload {
        items.push(data.clone());
    }
    let body = serde_json::to_string(&items).expect("serializing JSON event array");
    match ack_id {
        Some(id) => format!("42{id}{body}"),
        None => format!("42{body}"),
    }
}

/// Parses one Engine.IO / Socket.IO text frame.
pub fn parse(text: &str) -> Frame {
    let mut chars = text.chars();
    match chars.next() {
        Some('0') => {
            let open = serde_json::from_str::<Value>(chars.as_str()).unwrap_or(Value::Null);
            Frame::Open(open)
        }
        Some('1') => Frame::Close,
        Some('2') => Frame::Ping,
        Some('4') => parse_socket_packet(chars.as_str()),
        _ => Frame::Other,
    }
}

fn split_namespace(packet: &str) -> (String, &str) {
    if !packet.starts_with('/') {
        return ("/".to_string(), packet);
    }
    match packet.split_once(',') {
        Some((namespace, rest)) => (namespace.to_string(), rest),
        None => (packet.to_string(), ""),
    }
}

fn split_ack_id(rest: &str) -> (Option<u64>, &str) {
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return (None, rest);
    }
    let id = rest[..digits_len].parse::<u64>().ok();
    (id, &rest[digits_len..])
}

fn parse_socket_packet(packet: &str) -> Frame {
    let mut chars = packet.chars();
    let kind = chars.next();
    let (namespace, rest) = split_namespace(chars.as_str());
    match kind {
        Some('0') => {
            let sid = serde_json::from_str::<Value>(rest)
                .ok()
                .and_then(|v| v["sid"].as_str().map(str::to_string));
            Frame::Connected { namespace, sid }
        }
        Some('1') => Frame::Disconnected { namespace },
        Some('4') => {
            let message = serde_json::from_str::<Value>(rest)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_default();
            Frame::ConnectError { namespace, message }
        }
        Some('2') => {
            let (ack_id, body) = split_ack_id(rest);
            match serde_json::from_str::<Value>(body) {
                Ok(Value::Array(items)) => {
                    let mut iter = items.into_iter();
                    match iter.next() {
                        Some(Value::String(name)) => Frame::Event {
                            namespace,
                            ack_id,
                            name,
                            args: iter.collect(),
                            raw_body: body.to_string(),
                        },
                        _ => Frame::Other,
                    }
                }
                _ => Frame::Other,
            }
        }
        Some('3') => {
            let (Some(ack_id), body) = split_ack_id(rest) else {
                return Frame::Other;
            };
            match serde_json::from_str::<Value>(body) {
                Ok(Value::Array(args)) => Frame::Ack {
                    namespace,
                    ack_id,
                    args,
                    raw_body: body.to_string(),
                },
                _ => Frame::Other,
            }
        }
        _ => Frame::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_root_and_named_connect() {
        assert_eq!(connect("/", None), "40");
        assert_eq!(
            connect("/", Some(&json!({"token": "rmm_123"}))),
            r#"40{"token":"rmm_123"}"#
        );
        assert_eq!(
            connect("/devices", Some(&json!({"token": "rmm_123"}))),
            r#"40/devices,{"token":"rmm_123"}"#
        );
    }

    #[test]
    fn encodes_events_with_and_without_ack() {
        assert_eq!(emit("leave-room", None, None), r#"42["leave-room"]"#);
        assert_eq!(
            emit("open-room", Some(&json!({"maxPlayers": 4})), Some(7)),
            r#"427["open-room",{"maxPlayers":4}]"#
        );
    }

    #[test]
    fn parses_open_connected_event_and_ack() {
        assert!(matches!(
            parse(r#"0{"sid":"eio","pingInterval":25000,"pingTimeout":60000}"#),
            Frame::Open(v) if v["pingInterval"] == 25000
        ));
        assert_eq!(
            parse(r#"40{"sid":"sio-123"}"#),
            Frame::Connected {
                namespace: "/".into(),
                sid: Some("sio-123".into()),
            }
        );
        assert_eq!(
            parse(r#"431[null,{"u1":{"socketId":"s1"}}]"#),
            Frame::Ack {
                namespace: "/".into(),
                ack_id: 1,
                args: vec![Value::Null, json!({"u1": {"socketId": "s1"}})],
                raw_body: r#"[null,{"u1":{"socketId":"s1"}}]"#.into(),
            }
        );
        assert_eq!(
            parse(r#"42["users-updated",{"u1":{"socketId":"s1"}}]"#),
            Frame::Event {
                namespace: "/".into(),
                ack_id: None,
                name: "users-updated".into(),
                args: vec![json!({"u1": {"socketId": "s1"}})],
                raw_body: r#"["users-updated",{"u1":{"socketId":"s1"}}]"#.into(),
            }
        );
    }
}
