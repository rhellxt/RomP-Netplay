//! Netplay signaling, room discovery, and input protocol for RomM / EmulatorJS crossplay.

/// Build version tag for the RomP Netplay fork (incremented on every AppImage release build).
pub const NETPLAY_VERSION: &str = "netplay.26";

pub mod error;
pub mod guest;
pub mod host;
mod ice;
pub mod input;
mod link;
pub mod media;
pub mod protocol;
pub mod rest;
pub mod signaling;
pub mod socketio;
mod video_rx;
mod voice_mix;

pub use error::{Error, Result};
pub use guest::{GuestAudioQueue, GuestConfig, GuestEvent, NetplayGuest};
pub use host::{HostConfig, HostEvent, NetplayHost};
pub use input::{diff_pad_state, DataChannelMessage, InputEvent, RemotePadTracker};
pub use media::{
    detect_video_encoder, is_ffmpeg_available, refresh_video_encoder, set_ffmpeg_path,
    DecodedVideoFrame, EncoderInfo, StreamQuality, VoiceDecoder, VoiceEncoder,
    OPUS_FRAME_SAMPLES_PER_CHANNEL,
};
pub use protocol::{
    ChatMessage, IceCandidate, IceServer, IceUrls, IncomingSignal, OutgoingSignal, PlayerInfo,
    PlayerRoster, RoomExtra, RoomList, RoomRequest, RoomSummary, SessionDescription,
};
pub use rest::{NetplayAuth, RestClient};
pub use signaling::{SignalingClient, SignalingEvent};

/// Chooses the process's cryptography. WebRTC needs it as well as `wss`, and panics without it.
pub(crate) fn install_crypto_provider() {
    // An error only means that it was already chosen.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Generates a random RFC 4122 version-4 UUID string (`sessionid` / `userid`).
pub fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v4_has_expected_shape() {
        let a = new_uuid_v4();
        let b = new_uuid_v4();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert_ne!(a, b);
    }
}
