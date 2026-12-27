//! STUN/TURN servers for both engines: what RomM configures, minus what this build can't use.
//!
//! WebRTC refuses the whole configuration if a single entry is invalid, so one bad server in
//! RomM's settings would stop every connection. Entries are checked one by one instead.

use crate::protocol::{IceServer, IceUrls};
use crate::rest::{NetplayAuth, RestClient};
use std::time::Duration;
use tracing::warn;
use url::Url;
use webrtc::ice::url::{ProtoType, SchemeType, Url as IceUrl};
use webrtc::ice_transport::ice_server::RTCIceServer;

const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun1.l.google.com:19302",
];

/// Joining shouldn't wait long for this: there is a fallback.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Uses `configured`, or what RomM lists if it's empty, or public STUN if neither has a usable one.
pub(crate) async fn resolve(
    configured: &[IceServer],
    base_url: &Url,
    auth: &NetplayAuth,
) -> Vec<RTCIceServer> {
    let servers = if configured.is_empty() {
        fetch(base_url, auth).await
    } else {
        configured.to_vec()
    };
    usable_or_default(servers)
}

async fn fetch(base_url: &Url, auth: &NetplayAuth) -> Vec<IceServer> {
    let request = async {
        RestClient::new(base_url.clone(), auth.clone())?
            .fetch_ice_servers()
            .await
    };
    match tokio::time::timeout(FETCH_TIMEOUT, request).await {
        Ok(Ok(servers)) => servers,
        Ok(Err(err)) => {
            warn!(error = %err, "Could not read RomM's ICE servers; using public STUN");
            Vec::new()
        }
        Err(_) => {
            warn!("RomM took too long to list its ICE servers; using public STUN");
            Vec::new()
        }
    }
}

fn usable_or_default(servers: Vec<IceServer>) -> Vec<RTCIceServer> {
    let mut out: Vec<RTCIceServer> = servers
        .into_iter()
        .enumerate()
        .filter_map(|(entry, server)| usable(entry, server))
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

/// Keeps the URLs of `server` that can be used. The log names the entry by position, not by
/// address, because servers can be private.
fn usable(entry: usize, server: IceServer) -> Option<RTCIceServer> {
    let username = server.username.unwrap_or_default();
    let credential = server.credential.unwrap_or_default();
    let has_credentials = !username.is_empty() && !credential.is_empty();
    let urls: Vec<String> = match server.urls {
        IceUrls::Single(url) => vec![url],
        IceUrls::Multiple(urls) => urls,
    }
    .into_iter()
    .filter(|raw| match problem(raw, has_credentials) {
        Some(reason) => {
            warn!(entry, reason, "Ignoring an ICE server from RomM's settings");
            false
        }
        None => true,
    })
    .collect();
    (!urls.is_empty()).then_some(RTCIceServer {
        urls,
        username,
        credential,
    })
}

fn problem(raw: &str, has_credentials: bool) -> Option<&'static str> {
    let Ok(url) = IceUrl::parse_url(raw) else {
        return Some("invalid URL");
    };
    match url.scheme {
        SchemeType::Turns => Some("TURN over TLS is not supported; use turn: over UDP"),
        SchemeType::Turn if url.proto != ProtoType::Udp => {
            Some("TURN over TCP is not supported; use turn: over UDP")
        }
        SchemeType::Turn if !has_credentials => Some("TURN without username or credential"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::api::APIBuilder;
    use webrtc::peer_connection::configuration::RTCConfiguration;

    fn server(url: &str, login: Option<(&str, &str)>) -> IceServer {
        IceServer {
            urls: IceUrls::Single(url.into()),
            username: login.map(|(u, _)| u.into()),
            credential: login.map(|(_, c)| c.into()),
        }
    }

    #[tokio::test]
    async fn one_bad_server_does_not_stop_every_connection() {
        let servers = usable_or_default(vec![
            server("turn:turn.example:3478", None),
            server("https://not-ice.example", None),
            server("turns:turn.example:5349", Some(("u", "p"))),
            server("turn:turn.example:3478?transport=tcp", Some(("u", "p"))),
            server("turn:turn.example:3478?transport=udp", Some(("u", "p"))),
        ]);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].urls, ["turn:turn.example:3478?transport=udp"]);

        let pc = APIBuilder::new()
            .build()
            .new_peer_connection(RTCConfiguration {
                ice_servers: servers,
                ..Default::default()
            })
            .await
            .expect("the remaining servers are valid");
        pc.close().await.unwrap();
    }

    #[test]
    fn falls_back_to_public_stun_when_nothing_is_usable() {
        for servers in [vec![], vec![server("turn:turn.example", None)]] {
            let out = usable_or_default(servers);
            assert_eq!(out.len(), 1);
            assert!(out[0].urls.iter().all(|u| u.starts_with("stun:")));
        }
    }
}
