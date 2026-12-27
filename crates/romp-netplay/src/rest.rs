//! HTTP client for RomM Netplay endpoints (`GET /api/netplay/list`, `POST /api/login`, `GET /api/config`).

use crate::error::{Error, Result};
use crate::protocol::{IceServer, RoomList};
use reqwest::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use serde_json::Value;
use std::time::Duration;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Credentials used for RomM REST and `/netplay/socket.io` requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NetplayAuth {
    /// No credentials (works for joining password-protected rooms as a guest).
    #[default]
    Anonymous,
    /// RomM client token (`rmm_...`), sent as `Authorization: Bearer ...` and Socket.IO `auth.token`.
    BearerToken(String),
    /// Browser/session `Cookie` header value (e.g. `romm_session=...`), obtained via `POST /api/login`.
    SessionCookie(String),
    /// Sends both client token and session cookie (transition mode for RomM 5.5.2 -> future RomM).
    Both { token: String, cookie: String },
}

impl NetplayAuth {
    pub fn bearer_token(&self) -> Option<&str> {
        match self {
            Self::BearerToken(t) | Self::Both { token: t, .. } => Some(t.as_str()),
            Self::Anonymous | Self::SessionCookie(_) => None,
        }
    }

    pub fn cookie_header(&self) -> Option<&str> {
        match self {
            Self::SessionCookie(c) | Self::Both { cookie: c, .. } => Some(c.as_str()),
            Self::Anonymous | Self::BearerToken(_) => None,
        }
    }
}

/// Ensures a RomM base URL has a trailing slash so `Url::join` preserves any path prefix (e.g. `/romm/`).
pub fn normalize_base_url(base: &Url) -> Url {
    let mut url = base.clone();
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    url.set_query(None);
    url.set_fragment(None);
    url
}

#[derive(Clone)]
pub struct RestClient {
    base: Url,
    http: reqwest::Client,
    auth: NetplayAuth,
}

impl RestClient {
    pub fn new(base: Url, auth: NetplayAuth) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            base: normalize_base_url(&base),
            http,
            auth,
        })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    pub fn auth(&self) -> &NetplayAuth {
        &self.auth
    }

    /// Calls `GET /api/netplay/list?game_id=<game_id>`.
    pub async fn list_rooms(&self, game_id: i64) -> Result<RoomList> {
        let url = self
            .base
            .join("api/netplay/list")
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;
        let mut req = self.http.get(url).query(&[("game_id", game_id)]);
        req = apply_auth(req, &self.auth);

        let resp = req.send().await?;
        check_status(resp.status().as_u16())?;
        resp.json::<RoomList>()
            .await
            .map_err(|e| Error::Decode(e.to_string()))
    }

    /// Fetches unique `rom_id`s currently being played via `GET /api/activity` (used by the
    /// global Netplay Lobby to discover live rooms across all games on RomM 5.5+).
    pub async fn list_active_game_ids(&self) -> Result<Vec<i64>> {
        let url = self
            .base
            .join("api/activity")
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;
        let mut req = self.http.get(url);
        req = apply_auth(req, &self.auth);

        let resp = req.send().await?;
        if resp.status().as_u16() == 404 || resp.status().as_u16() == 403 {
            return Ok(Vec::new());
        }
        check_status(resp.status().as_u16())?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| Error::Decode(e.to_string()))?;
        let mut ids = Vec::new();
        if let Some(items) = body.as_array() {
            for item in items {
                if let Some(id) = item.get("rom_id").and_then(Value::as_i64) {
                    if id > 0 && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        Ok(ids)
    }

    /// Reads `EJS_NETPLAY_ICE_SERVERS` from `GET /api/config` if configured on the RomM server.
    pub async fn fetch_ice_servers(&self) -> Result<Vec<IceServer>> {
        let url = self
            .base
            .join("api/config")
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;
        let mut req = self.http.get(url);
        req = apply_auth(req, &self.auth);

        let resp = req.send().await?;
        check_status(resp.status().as_u16())?;
        let body: Value = resp
            .json()
            .await
            .map_err(|e| Error::Decode(e.to_string()))?;
        let Some(raw) = body.get("EJS_NETPLAY_ICE_SERVERS") else {
            return Ok(Vec::new());
        };
        let Some(entries) = raw.as_array() else {
            return Ok(Vec::new());
        };
        // One malformed entry must not discard the others, such as the only TURN server.
        Ok(entries
            .iter()
            .enumerate()
            .filter_map(|(entry, value)| match serde_json::from_value(value.clone()) {
                Ok(server) => Some(server),
                Err(err) => {
                    tracing::warn!(entry, error = %err, "Ignoring a malformed ICE server from RomM");
                    None
                }
            })
            .collect())
    }

    /// Signs in via `POST /api/login` using HTTP Basic credentials and returns the `Cookie` header
    /// string (e.g. `romm_session=...`) required by RomM 5.5.2's `/netplay/socket.io` handshake.
    pub async fn login_session_cookie(
        base: &Url,
        username: &str,
        password: &str,
    ) -> Result<String> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        let url = normalize_base_url(base)
            .join("api/login")
            .map_err(|e| Error::InvalidUrl(e.to_string()))?;

        let resp = http
            .post(url)
            .basic_auth(username, Some(password))
            .send()
            .await?;
        check_status(resp.status().as_u16())?;

        let pairs: Vec<String> = resp
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|val| val.to_str().ok())
            .filter_map(|raw| raw.split(';').next())
            .map(str::trim)
            .filter(|pair| pair.contains('='))
            .map(str::to_string)
            .collect();

        if pairs.is_empty() {
            return Err(Error::Unauthorized(
                "login succeeded without setting a session cookie".into(),
            ));
        }
        Ok(pairs.join("; "))
    }
}

fn apply_auth(mut req: reqwest::RequestBuilder, auth: &NetplayAuth) -> reqwest::RequestBuilder {
    if let Some(token) = auth.bearer_token() {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(cookie) = auth.cookie_header() {
        req = req.header(COOKIE, cookie);
    }
    req
}

fn check_status(status: u16) -> Result<()> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => Err(Error::Unauthorized(format!("HTTP {status}"))),
        other => Err(Error::HttpStatus(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn lists_rooms_with_bearer_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/netplay/list"))
            .and(query_param("game_id", "42"))
            .and(header("authorization", "Bearer rmm_secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "room-1": {
                    "room_name": "Mario Kart",
                    "current": 1,
                    "max": 4,
                    "player_name": "Anderson",
                    "hasPassword": false
                }
            })))
            .mount(&server)
            .await;

        let base = Url::parse(&server.uri()).unwrap();
        let client = RestClient::new(base, NetplayAuth::BearerToken("rmm_secret".into())).unwrap();
        let rooms = client.list_rooms(42).await.unwrap();
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms["room-1"].room_name, "Mario Kart");
    }

    #[tokio::test]
    async fn a_malformed_ice_server_does_not_discard_the_others() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/config"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "EJS_NETPLAY_ICE_SERVERS": [{ "url": "typo" }, { "urls": "stun:stun.example" }]
            })))
            .mount(&server)
            .await;
        let base = Url::parse(&server.uri()).unwrap();
        let client = RestClient::new(base, NetplayAuth::Anonymous).unwrap();
        assert_eq!(client.fetch_ice_servers().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn login_extracts_session_cookie_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/login"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header(
                        "set-cookie",
                        "romm_session=sess123; Path=/; HttpOnly; SameSite=Strict",
                    )
                    .append_header("set-cookie", "romm_csrftoken=csrf456; Path=/"),
            )
            .mount(&server)
            .await;

        let base = Url::parse(&server.uri()).unwrap();
        let cookie = RestClient::login_session_cookie(&base, "alice", "pw")
            .await
            .unwrap();
        assert_eq!(cookie, "romm_session=sess123; romm_csrftoken=csrf456");
    }
}
