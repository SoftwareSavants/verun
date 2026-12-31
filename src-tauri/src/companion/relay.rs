//! HTTP client helpers for the relay server (`X-Verun-Auth` signed REST).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::auth::build_auth_header;
use super::keys::CompanionKeys;

#[derive(Debug, Clone)]
pub enum RelayError {
    RateLimited { retry_after_s: Option<u64> },
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Gone(String),
    Http { status: u16, message: String },
    Transport(String),
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayError::RateLimited { retry_after_s } => match retry_after_s {
                Some(s) => write!(f, "rate_limited (retry after {}s)", s),
                None => write!(f, "rate_limited"),
            },
            RelayError::Unauthorized(m) => write!(f, "unauthorized: {}", m),
            RelayError::Forbidden(m) => write!(f, "forbidden: {}", m),
            RelayError::NotFound(m) => write!(f, "not_found: {}", m),
            RelayError::Gone(m) => write!(f, "gone: {}", m),
            RelayError::Http { status, message } => write!(f, "http {}: {}", status, message),
            RelayError::Transport(m) => write!(f, "transport: {}", m),
        }
    }
}

impl std::error::Error for RelayError {}

impl From<RelayError> for String {
    fn from(e: RelayError) -> String {
        e.to_string()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairInitRequest<'a> {
    pub pairing_commit: &'a str,
    pub desktop_device_id: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairInitResponse {
    pub pair_session_id: String,
    pub expires_at: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairFetchResponse {
    pub handshake: Option<String>,
    pub phone_device_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCompleteRequest<'a> {
    pub pair_session_id: &'a str,
    pub desktop_device_id: &'a str,
    pub phone_device_id: &'a str,
    pub response: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRevokeRequest<'a> {
    pub device_id: &'a str,
    pub peer_device_id: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRevokeResponse {
    pub ok: bool,
    pub revoked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterIdentityRequest {
    pub device_id: String,
    pub signing_pk: String,
    pub nonce: String,
    pub timestamp: i64,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation_signature: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterIdentityResponse {
    pub ok: bool,
    pub status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRequest<'a> {
    pub sender_device_id: &'a str,
    pub target_device_id: &'a str,
    pub kind: &'a str,
    pub encrypted_payload: String,
    pub time_sensitive: bool,
    pub nonce: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushResponse {
    pub ok: bool,
    pub dispatched_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    Dispatched { at_ms: i64 },
    IdempotentReplay,
    DeadToken,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsChallenge {
    pub nonce: String,
    pub timestamp: i64,
}

#[derive(Clone)]
pub struct RelayCreds {
    pub device_id: String,
    pub signing_sk: [u8; 32],
}

#[derive(Clone)]
pub struct RelayClient {
    client: reqwest::Client,
    base: String,
    creds: RelayCreds,
}

pub trait AuthClock: Send + Sync {
    fn now_ms(&self) -> i64;
    fn fill_nonce(&self, out: &mut [u8]);
}

pub struct SystemClock;

impl AuthClock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    fn fill_nonce(&self, out: &mut [u8]) {
        rand::thread_rng().fill_bytes(out);
    }
}

impl RelayClient {
    pub fn new(base: String, creds: RelayCreds) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("reqwest client"),
            base: base.trim_end_matches('/').to_string(),
            creds,
        }
    }

    pub fn for_keys(base: String, keys: &CompanionKeys) -> Self {
        let creds = RelayCreds {
            device_id: keys.device_id.clone(),
            signing_sk: keys.ed_secret,
        };
        Self::new(base, creds)
    }

    async fn send_signed(
        &self,
        method: reqwest::Method,
        path_and_query: &str,
        body_bytes: Vec<u8>,
    ) -> Result<reqwest::Response, RelayError> {
        self.send_signed_with(&SystemClock, method, path_and_query, body_bytes)
            .await
    }

    async fn send_signed_with(
        &self,
        clock: &dyn AuthClock,
        method: reqwest::Method,
        path_and_query: &str,
        body_bytes: Vec<u8>,
    ) -> Result<reqwest::Response, RelayError> {
        let mut nonce = [0u8; 16];
        clock.fill_nonce(&mut nonce);
        let ts = clock.now_ms();
        let method_str = method.as_str().to_string();
        let header = build_auth_header(
            &self.creds.signing_sk,
            &self.creds.device_id,
            &method_str,
            path_and_query,
            &body_bytes,
            &nonce,
            ts,
        );

        let url = format!("{}{}", self.base, path_and_query);
        let mut req = self.client.request(method, &url).header("x-verun-auth", header);
        if !body_bytes.is_empty() {
            req = req
                .header("content-type", "application/json")
                .body(body_bytes);
        }
        req.send()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))
    }

    pub async fn ws_challenge(&self) -> Result<WsChallenge, RelayError> {
        let url = format!(
            "{}/ws/challenge?deviceId={}",
            self.base,
            urlencoding::encode(&self.creds.device_id),
        );
        let res = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = check_status(res, "ws_challenge").await?;
        res.json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))
    }

    pub async fn pair_init(&self, commit_b64: &str) -> Result<PairInitResponse, RelayError> {
        let body = PairInitRequest {
            pairing_commit: commit_b64,
            desktop_device_id: &self.creds.device_id,
        };
        let bytes =
            serde_json::to_vec(&body).map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = self
            .send_signed(reqwest::Method::POST, "/pair/init", bytes)
            .await?;
        let res = check_status(res, "pair_init").await?;
        res.json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))
    }

    pub async fn pair_fetch(&self, pair_session_id: &str) -> Result<PairFetchResponse, RelayError> {
        let path_and_query = format!(
            "/pair/fetch?desktopDeviceId={}&pairSessionId={}",
            urlencoding::encode(&self.creds.device_id),
            urlencoding::encode(pair_session_id),
        );
        let res = self
            .send_signed(reqwest::Method::GET, &path_and_query, Vec::new())
            .await?;
        let res = check_status(res, "pair_fetch").await?;
        res.json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))
    }

    pub async fn register_identity(
        &self,
        body: &RegisterIdentityRequest,
    ) -> Result<RegisterIdentityResponse, RelayError> {
        let bytes =
            serde_json::to_vec(body).map_err(|e| RelayError::Transport(e.to_string()))?;
        let url = format!("{}/devices/register-identity", self.base);
        let res = self
            .client
            .post(&url)
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = check_status(res, "register_identity").await?;
        res.json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))
    }

    pub async fn pair_complete(
        &self,
        pair_session_id: &str,
        phone_did: &str,
        msg2: &[u8],
    ) -> Result<(), RelayError> {
        let body = PairCompleteRequest {
            pair_session_id,
            desktop_device_id: &self.creds.device_id,
            phone_device_id: phone_did,
            response: B64.encode(msg2),
        };
        let bytes =
            serde_json::to_vec(&body).map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = self
            .send_signed(reqwest::Method::POST, "/pair/complete", bytes)
            .await?;
        check_status(res, "pair_complete").await?;
        Ok(())
    }

    pub async fn revoke_pair(&self, peer_device_id: &str) -> Result<bool, RelayError> {
        let body = PairRevokeRequest {
            device_id: &self.creds.device_id,
            peer_device_id,
        };
        let bytes =
            serde_json::to_vec(&body).map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = self
            .send_signed(reqwest::Method::POST, "/pair/revoke", bytes)
            .await?;
        let res = check_status(res, "pair_revoke").await?;
        let parsed: PairRevokeResponse = res
            .json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))?;
        Ok(parsed.revoked)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn push(
        &self,
        target_device_id: &str,
        kind: &str,
        encrypted_payload: &[u8],
        nonce: &[u8],
        time_sensitive: bool,
        idempotency_key: Option<&str>,
    ) -> Result<PushOutcome, RelayError> {
        let body = PushRequest {
            sender_device_id: &self.creds.device_id,
            target_device_id,
            kind,
            encrypted_payload: B64.encode(encrypted_payload),
            time_sensitive,
            nonce: B64.encode(nonce),
            idempotency_key: idempotency_key.map(String::from),
        };
        let bytes =
            serde_json::to_vec(&body).map_err(|e| RelayError::Transport(e.to_string()))?;
        let res = self
            .send_signed(reqwest::Method::POST, "/push", bytes)
            .await?;
        let status = res.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            return Ok(PushOutcome::DeadToken);
        }
        let res = check_status(res, "push").await?;
        let parsed: PushResponse = res
            .json()
            .await
            .map_err(|e| RelayError::Transport(e.to_string()))?;
        if !parsed.ok {
            return Ok(PushOutcome::DeadToken);
        }
        Ok(PushOutcome::Dispatched {
            at_ms: parsed.dispatched_at,
        })
    }
}

async fn check_status(
    res: reqwest::Response,
    op: &str,
) -> Result<reqwest::Response, RelayError> {
    let status = res.status();
    if status.is_success() {
        return Ok(res);
    }
    let code = status.as_u16();
    let retry_after_s = res
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let body = res.text().await.unwrap_or_default();
    let message = if body.is_empty() {
        op.to_string()
    } else {
        format!("{}: {}", op, body)
    };
    Err(match code {
        429 => RelayError::RateLimited { retry_after_s },
        401 => RelayError::Unauthorized(message),
        403 => RelayError::Forbidden(message),
        404 => RelayError::NotFound(message),
        410 => RelayError::Gone(message),
        _ => RelayError::Http { status: code, message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{SigningKey, VerifyingKey};
    use wiremock::matchers::{header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_creds() -> (RelayCreds, VerifyingKey) {
        let sk_bytes: [u8; 32] = [1u8; 32];
        let sk = SigningKey::from_bytes(&sk_bytes);
        let pk: VerifyingKey = (&sk).into();
        (
            RelayCreds {
                device_id: "00000000-0000-0000-0000-000000000042".into(),
                signing_sk: sk_bytes,
            },
            pk,
        )
    }

    #[tokio::test]
    async fn revoke_pair_posts_signed_request() {
        let server = MockServer::start().await;
        let (creds, _) = test_creds();
        Mock::given(method("POST"))
            .and(path("/pair/revoke"))
            .and(header_exists("x-verun-auth"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "revoked": true,
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = RelayClient::new(server.uri(), creds);
        let revoked = client
            .revoke_pair("11111111-1111-4111-8111-111111111111")
            .await
            .unwrap();
        assert!(revoked);
    }

    #[tokio::test]
    async fn push_maps_410_gone_to_dead_token() {
        let server = MockServer::start().await;
        let (creds, _) = test_creds();
        Mock::given(method("POST"))
            .and(path("/push"))
            .respond_with(ResponseTemplate::new(410))
            .expect(1)
            .mount(&server)
            .await;

        let client = RelayClient::new(server.uri(), creds);
        let outcome = client
            .push("peer-1", "approval", &[1, 2, 3], &[4; 12], true, Some("k1"))
            .await
            .unwrap();
        assert_eq!(outcome, PushOutcome::DeadToken);
    }
}
