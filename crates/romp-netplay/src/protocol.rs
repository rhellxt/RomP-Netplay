//! Literal RomM 5.5.2 and EmulatorJS nightly Netplay wire types.

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Entry returned by `GET /api/netplay/list?game_id=<id>`, keyed by `session_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSummary {
    pub room_name: String,
    pub current: u32,
    pub max: u32,
    pub player_name: String,
    #[serde(rename = "hasPassword")]
    pub has_password: bool,
}

/// Room map returned by `GET /api/netplay/list?game_id=<id>`.
pub type RoomList = BTreeMap<String, RoomSummary>;

/// Player metadata stored in RomM's room map (`users-updated` and `join-room` ack).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerInfo {
    #[serde(rename = "socketId")]
    pub socket_id: String,
    pub player_name: String,
    #[serde(default)]
    pub userid: Option<String>,
    #[serde(rename = "playerId", default)]
    pub player_id: Option<String>,
}

/// Ordered map of players in a room.
///
/// Note: EmulatorJS derives the 0-based player index (`0` = P1/Host, `1` = P2, ...)
/// from the insertion order of keys returned by RomM in `users-updated`.
/// We preserve server key order via a `Vec<(String, PlayerInfo)>` helper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerRoster {
    entries: Vec<(String, PlayerInfo)>,
}

impl<'de> Deserialize<'de> for PlayerRoster {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RosterVisitor;

        impl<'de> Visitor<'de> for RosterVisitor {
            type Value = PlayerRoster;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object mapping player IDs to PlayerInfo")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((id, info)) = map.next_entry::<String, PlayerInfo>()? {
                    entries.push((id, info));
                }
                Ok(PlayerRoster { entries })
            }
        }

        deserializer.deserialize_map(RosterVisitor)
    }
}

impl PlayerRoster {
    /// Parses a `PlayerRoster` directly from a JSON object string, preserving wire key order.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    pub fn entries(&self) -> &[(String, PlayerInfo)] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 0-based player port index for a `userid`, matching EmulatorJS `getUserIndex`.
    pub fn index_of_user(&self, userid: &str) -> Option<u8> {
        self.entries
            .iter()
            .position(|(id, _)| id == userid)
            .and_then(|idx| u8::try_from(idx).ok())
    }

    /// 0-based player port index for a `socketId`.
    pub fn index_of_socket(&self, socket_id: &str) -> Option<u8> {
        self.entries
            .iter()
            .position(|(_, info)| info.socket_id == socket_id)
            .and_then(|idx| u8::try_from(idx).ok())
    }
}

/// Extra room metadata sent inside `open-room` and `join-room` payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomExtra {
    pub sessionid: String,
    pub userid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    pub game_id: i64,
    pub room_name: String,
    pub player_name: String,
}

/// Payload for `open-room` and `join-room` Socket.IO events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRequest {
    pub extra: RoomExtra,
    #[serde(rename = "maxPlayers", skip_serializing_if = "Option::is_none")]
    pub max_players: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// SDP session description (`RTCSessionDescriptionInit` JSON shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescription {
    #[serde(rename = "type")]
    pub kind: String,
    pub sdp: String,
    /// Not part of WebRTC: numbers the offer, and the answer repeats it, so the Host can tell an
    /// answer to an offer it already replaced. EmulatorJS and browsers ignore and omit it.
    #[serde(rename = "rompOffer", default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<u32>,
}

/// ICE candidate (`RTCIceCandidateInit` JSON shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceCandidate {
    pub candidate: String,
    #[serde(rename = "sdpMid", default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(
        rename = "sdpMLineIndex",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sdp_mline_index: Option<u16>,
    #[serde(
        rename = "usernameFragment",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub username_fragment: Option<String>,
    /// RomP's number for the offer this candidate belongs to, as in [`SessionDescription`].
    #[serde(rename = "rompOffer", default, skip_serializing_if = "Option::is_none")]
    pub offer_id: Option<u32>,
}

impl IceCandidate {
    /// Whether it belongs to a connection already replaced. Adding it to the new one is harmful: on
    /// Windows, probing the closed port makes the next read fail, and WebRTC drops the socket.
    pub(crate) fn is_stale(&self, current: Option<u32>) -> bool {
        matches!((self.offer_id, current), (Some(own), Some(current)) if own != current)
    }
}

/// Outgoing `webrtc-signal` payload sent to RomM (server validates peer membership and rewrites `target` -> `sender`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingSignal {
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<SessionDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<SessionDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<IceCandidate>,
    #[serde(rename = "requestRenegotiate", skip_serializing_if = "Option::is_none")]
    pub request_renegotiate: Option<bool>,
}

impl OutgoingSignal {
    pub fn offer(target: impl Into<String>, sdp: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            offer: Some(SessionDescription {
                kind: "offer".into(),
                sdp: sdp.into(),
                offer_id: None,
            }),
            answer: None,
            candidate: None,
            request_renegotiate: None,
        }
    }

    pub fn answer(target: impl Into<String>, sdp: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            offer: None,
            answer: Some(SessionDescription {
                kind: "answer".into(),
                sdp: sdp.into(),
                offer_id: None,
            }),
            candidate: None,
            request_renegotiate: None,
        }
    }

    /// Sets the number of the offer this is, or answers.
    pub fn with_offer_id(mut self, id: Option<u32>) -> Self {
        for description in [&mut self.offer, &mut self.answer].into_iter().flatten() {
            description.offer_id = id;
        }
        self
    }

    pub fn candidate(target: impl Into<String>, candidate: IceCandidate) -> Self {
        Self {
            target: target.into(),
            offer: None,
            answer: None,
            candidate: Some(candidate),
            request_renegotiate: None,
        }
    }

    pub fn request_renegotiate(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            offer: None,
            answer: None,
            candidate: None,
            request_renegotiate: Some(true),
        }
    }
}

/// Incoming `webrtc-signal` payload relayed by RomM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingSignal {
    pub sender: String,
    #[serde(default)]
    pub offer: Option<SessionDescription>,
    #[serde(default)]
    pub answer: Option<SessionDescription>,
    #[serde(default)]
    pub candidate: Option<IceCandidate>,
    #[serde(rename = "requestRenegotiate", default)]
    pub request_renegotiate: bool,
}

/// STUN/TURN server entry (matches `EJS_NETPLAY_ICE_SERVERS` JSON shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IceServer {
    pub urls: IceUrls,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IceUrls {
    Single(String),
    Multiple(Vec<String>),
}

/// Room chat message carried over Socket.IO `data-message` (compatible with EmulatorJS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub from: String,
    pub player_name: String,
    pub message: String,
}

impl ChatMessage {
    /// Parses an EmulatorJS `data-message` JSON payload containing `{"chat-message": {...}}`.
    pub fn from_data_message(value: &serde_json::Value) -> Option<Self> {
        let obj = value.get("chat-message")?;
        let message = obj.get("message")?.as_str()?.trim();
        if message.is_empty() {
            return None;
        }
        let from = obj
            .get("from")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let player_name = obj
            .get("player_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Player")
            .to_string();
        Some(Self {
            from,
            player_name,
            message: message.to_string(),
        })
    }

    /// Encodes a room-wide chat payload in EmulatorJS's exact `data-message` format.
    pub fn to_data_message(userid: &str, player_name: &str, message: &str) -> serde_json::Value {
        serde_json::json!({
            "chat-message": {
                "from": userid,
                "to": "all",
                "player_name": player_name,
                "message": message,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn room_list_matches_romm_api_shape() {
        let raw = json!({
            "abc-123": {
                "room_name": "SNES Coop",
                "current": 1,
                "max": 4,
                "player_name": "Anderson",
                "hasPassword": true
            }
        });
        let list: RoomList = serde_json::from_value(raw).unwrap();
        let room = &list["abc-123"];
        assert_eq!(room.room_name, "SNES Coop");
        assert_eq!((room.current, room.max), (1, 4));
        assert_eq!(room.player_name, "Anderson");
        assert!(room.has_password);
    }

    #[test]
    fn roster_preserves_wire_insertion_order_for_player_indices() {
        // Deliberately place "z-host" before "a-guest" to ensure keys are NOT alphabetically sorted.
        let raw = r#"{
            "z-host": {
                "socketId": "s1",
                "player_name": "Host",
                "userid": "z-host",
                "playerId": null
            },
            "a-guest": {
                "socketId": "s2",
                "player_name": "Guest",
                "userid": "a-guest",
                "playerId": null
            }
        }"#;
        let roster = PlayerRoster::from_json_str(raw).unwrap();
        assert_eq!(roster.len(), 2);
        assert_eq!(roster.index_of_user("z-host"), Some(0));
        assert_eq!(roster.index_of_user("a-guest"), Some(1));
        assert_eq!(roster.index_of_socket("s1"), Some(0));
        assert_eq!(roster.index_of_socket("s2"), Some(1));
    }

    #[test]
    fn only_candidates_of_another_numbered_offer_are_stale() {
        let candidate = |json: &str| serde_json::from_str::<IceCandidate>(json).unwrap();
        let numbered = candidate(r#"{"candidate":"candidate:1","rompOffer":3}"#);
        assert!(numbered.is_stale(Some(4)));
        assert!(!numbered.is_stale(Some(3)));
        assert!(!numbered.is_stale(None));
        // EmulatorJS doesn't number its own.
        assert!(!candidate(r#"{"candidate":"candidate:1"}"#).is_stale(Some(4)));
    }

    #[test]
    fn outgoing_signal_serializes_expected_fields() {
        let offer = serde_json::to_value(OutgoingSignal::offer("sid-2", "v=0\r\n")).unwrap();
        assert_eq!(
            offer,
            json!({
                "target": "sid-2",
                "offer": { "type": "offer", "sdp": "v=0\r\n" }
            })
        );

        let numbered = OutgoingSignal::answer("sid-1", "v=0").with_offer_id(Some(7));
        let numbered = serde_json::to_value(numbered).unwrap();
        assert_eq!(numbered["answer"]["rompOffer"], 7);

        let reneg = serde_json::to_value(OutgoingSignal::request_renegotiate("sid-1")).unwrap();
        assert_eq!(
            reneg,
            json!({
                "target": "sid-1",
                "requestRenegotiate": true
            })
        );
    }
}
