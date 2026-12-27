use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid server URL: {0}")]
    InvalidUrl(String),

    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("authentication failed ({0})")]
    Unauthorized(String),

    #[error("server returned HTTP status {0}")]
    HttpStatus(u16),

    #[error("failed to decode server response: {0}")]
    Decode(String),

    #[error("WebSocket connection failed: {0}")]
    WebSocket(String),

    #[error("signaling connection closed")]
    Closed,

    #[error("the connection to RomM was lost")]
    RommLost,

    #[error("could not connect to the Host; this network may need a TURN server in RomM")]
    HostUnreachable,

    #[error("operation timed out")]
    Timeout,

    #[error("room rejected by server: {0}")]
    RoomRejected(String),

    #[error("unexpected protocol message: {0}")]
    Protocol(String),
}

pub type Result<T> = std::result::Result<T, Error>;
