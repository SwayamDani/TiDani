//! The two cloud calls the node makes for Drive, and what their answers mean.
//!
//! Every request carries a fresh node API token signed with the device key (single use, 60 s).
//! Nothing here ever puts a URL, header, token, response body or file name in an error: an
//! [`ApiError`] is a kind and, for rate limits, a number.

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use relay::clock::Clock;
use relay::connect::{DeviceKey, API_AUDIENCE};
use ring::digest;
use serde::{Deserialize, Serialize};

/// How much of an error response is read to find its `detail`.
const ERROR_BODY_LIMIT: u64 = 4096;
/// The largest `synced` answer accepted.
const LIST_LIMIT: u64 = 32 * 1024 * 1024;
const SYNCED_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The blocking client has no per-read timeout, so an export gets one generous overall limit.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// One file the owner registered, as the cloud lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedFile {
    /// Drive's file id.
    pub id: String,
    /// The name Drive gave it (null until the cloud backfilled it).
    #[serde(default)]
    pub name: Option<String>,
    /// Drive's MIME type.
    #[serde(default, rename = "mimeType")]
    pub mime_type: Option<String>,
    /// Drive's `modifiedTime`, when the cloud sends it.
    #[serde(default, rename = "modifiedTime")]
    pub modified_time: Option<String>,
    /// In Drive's trash: treated as removed.
    #[serde(default)]
    pub trashed: bool,
}

/// Why a cloud call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// 429 (the edge): wait, at least `retry_after`.
    RateLimited {
        /// The server's `Retry-After`, in seconds, if it sent one.
        retry_after: Option<Duration>,
    },
    /// 503, 504 or another 5xx from the edge or the worker.
    Unavailable {
        /// The status.
        status: u16,
    },
    /// 502 "Drive export failed": Google refused this file (permission, deleted, limits).
    ExportFailed,
    /// 502 "Failed to refresh Google token".
    RefreshFailed,
    /// 401 `reauth_required`: Google refused the stored refresh token; the owner must sign in again.
    ReauthRequired,
    /// 404: no Google Drive connection.
    NotLinked,
    /// 403: this node's token was refused, or it has no active workspace.
    Refused,
    /// The download passed the byte cap.
    TooLarge,
    /// Could not reach the cloud, or the connection broke or timed out.
    Network,
    /// An answer this client does not understand.
    BadResponse,
    /// The local sink (the staging file) failed.
    Io,
}

impl ApiError {
    /// A short word for logs and the status.
    pub fn kind(&self) -> &'static str {
        match self {
            ApiError::RateLimited { .. } => "rate_limited",
            ApiError::Unavailable { .. } => "unavailable",
            ApiError::ExportFailed => "export_failed",
            ApiError::RefreshFailed => "refresh_failed",
            ApiError::ReauthRequired => "reauth_required",
            ApiError::NotLinked => "not_linked",
            ApiError::Refused => "refused",
            ApiError::TooLarge => "too_large",
            ApiError::Network => "network",
            ApiError::BadResponse => "bad_response",
            ApiError::Io => "io",
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Unavailable { status } => write!(f, "drive: unavailable ({status})"),
            other => write!(f, "drive: {}", other.kind()),
        }
    }
}

impl std::error::Error for ApiError {}

/// A finished download: what was written and its SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Download {
    /// Bytes written to the sink.
    pub bytes: u64,
    /// SHA-256 of those bytes.
    pub sha256: [u8; 32],
}

impl Download {
    /// The digest as lower-case hex.
    pub fn hex(&self) -> String {
        self.sha256.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The cloud as the sync needs it.
pub trait CloudApi: Send + Sync {
    /// The files registered for this node (`GET /connectors/gdrive/oauth/synced`).
    fn synced(&self) -> Result<Vec<SyncedFile>, ApiError>;
    /// Streams one file's content into `out`, failing with [`ApiError::TooLarge`] as soon as it
    /// passes `max_bytes` (`GET /connectors/gdrive/oauth/files/{id}/export`).
    fn export(&self, file_id: &str, max_bytes: Option<u64>, out: &mut dyn Write) -> Result<Download, ApiError>;
}

/// [`CloudApi`] over HTTPS (blocking).
pub struct HttpCloud {
    base: String,
    key: Arc<DeviceKey>,
    clock: Arc<dyn Clock>,
    client: reqwest::blocking::Client,
}

impl std::fmt::Debug for HttpCloud {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpCloud").field("server", &self.base).finish()
    }
}

impl HttpCloud {
    /// A client for the cloud at `server_url`, signing with `key`.
    ///
    /// Safe to call from async code (the node's `serve` does): reqwest's blocking builder
    /// refuses to run on a tokio worker, so the client is built on a short-lived plain thread.
    /// Requests must still be made off the async runtime, as the sync's own threads do.
    pub fn new(server_url: &str, key: Arc<DeviceKey>, clock: Arc<dyn Clock>) -> Result<HttpCloud, ApiError> {
        let build = || {
            reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(None)
                .build()
        };
        let client = std::thread::scope(|s| s.spawn(build).join())
            .map_err(|_| ApiError::Network)?
            .map_err(|_| ApiError::Network)?;
        Ok(HttpCloud { base: server_url.trim_end_matches('/').to_string(), key, clock, client })
    }

    fn get(&self, path: &str, timeout: Duration) -> Result<reqwest::blocking::Response, ApiError> {
        let token = self.key.fresh(API_AUDIENCE, self.clock.unix()).map_err(|_| ApiError::Network)?;
        let response = self
            .client
            .get(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {token}"))
            .timeout(timeout)
            .send()
            .map_err(|_| ApiError::Network)?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(classify(response))
        }
    }
}

/// The error for a non-2xx response: its status and, where the status is shared, the JSON
/// `detail` the cloud sends. Reads at most 4 KiB of the body and never keeps it.
fn classify(response: reqwest::blocking::Response) -> ApiError {
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let mut body = Vec::new();
    // A failed read leaves the detail unknown, which classifies conservatively below.
    let _ = response.take(ERROR_BODY_LIMIT).read_to_end(&mut body);
    let detail = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("detail").and_then(|d| d.as_str().map(str::to_string)))
        .unwrap_or_default();
    classify_status(status, &detail, retry_after)
}

fn classify_status(status: u16, detail: &str, retry_after: Option<Duration>) -> ApiError {
    match status {
        429 => ApiError::RateLimited { retry_after },
        401 if detail == "reauth_required" => ApiError::ReauthRequired,
        401 | 403 => ApiError::Refused,
        404 if detail == "No Google Drive connection found" || detail == "Account not found" => ApiError::NotLinked,
        502 if detail == "Failed to refresh Google token" => ApiError::RefreshFailed,
        502 if detail == "Drive export failed" => ApiError::ExportFailed,
        500..=599 => ApiError::Unavailable { status },
        _ => ApiError::BadResponse,
    }
}

/// Percent-encodes everything but unreserved characters (RFC 3986), so an id is one path segment.
fn encode_segment(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl CloudApi for HttpCloud {
    fn synced(&self) -> Result<Vec<SyncedFile>, ApiError> {
        let response = self.get("/connectors/gdrive/oauth/synced", SYNCED_TIMEOUT)?;
        let mut body = Vec::new();
        response.take(LIST_LIMIT).read_to_end(&mut body).map_err(|_| ApiError::Network)?;
        serde_json::from_slice(&body).map_err(|_| ApiError::BadResponse)
    }

    fn export(&self, file_id: &str, max_bytes: Option<u64>, out: &mut dyn Write) -> Result<Download, ApiError> {
        let path = format!("/connectors/gdrive/oauth/files/{}/export", encode_segment(file_id));
        let mut response = self.get(&path, EXPORT_TIMEOUT)?;
        if let (Some(cap), Some(len)) = (max_bytes, response.content_length()) {
            if len > cap {
                return Err(ApiError::TooLarge);
            }
        }
        let mut context = digest::Context::new(&digest::SHA256);
        let mut total = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let n = match response.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(ApiError::Network),
            };
            total += n as u64;
            if max_bytes.is_some_and(|cap| total > cap) {
                return Err(ApiError::TooLarge);
            }
            context.update(&buffer[..n]);
            out.write_all(&buffer[..n]).map_err(|_| ApiError::Io)?;
        }
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(context.finish().as_ref());
        Ok(Download { bytes: total, sha256 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_details() {
        let s = |status, detail| classify_status(status, detail, Some(Duration::from_secs(7)));
        assert_eq!(s(429, ""), ApiError::RateLimited { retry_after: Some(Duration::from_secs(7)) });
        assert_eq!(s(503, ""), ApiError::Unavailable { status: 503 });
        assert_eq!(s(504, ""), ApiError::Unavailable { status: 504 });
        assert_eq!(s(502, "Drive export failed"), ApiError::ExportFailed);
        assert_eq!(s(502, "Failed to refresh Google token"), ApiError::RefreshFailed);
        assert_eq!(s(502, "other"), ApiError::Unavailable { status: 502 });
        assert_eq!(s(401, "reauth_required"), ApiError::ReauthRequired);
        assert_eq!(s(401, "Authorization header missing"), ApiError::Refused);
        assert_eq!(s(404, "No Google Drive connection found"), ApiError::NotLinked);
        assert_eq!(s(404, "nope"), ApiError::BadResponse);
        assert_eq!(s(403, "Node token required"), ApiError::Refused);
        assert_eq!(s(418, ""), ApiError::BadResponse);
    }

    #[test]
    fn ids_become_one_path_segment() {
        assert_eq!(encode_segment("abc-DEF_1.2~"), "abc-DEF_1.2~");
        assert_eq!(encode_segment("a/b?c#d e"), "a%2Fb%3Fc%23d%20e");
        assert_eq!(encode_segment("é"), "%C3%A9");
    }

    #[test]
    fn display_carries_no_detail() {
        let all = [
            ApiError::RateLimited { retry_after: Some(Duration::from_secs(1)) },
            ApiError::Unavailable { status: 503 },
            ApiError::ExportFailed,
            ApiError::RefreshFailed,
            ApiError::ReauthRequired,
            ApiError::NotLinked,
            ApiError::Refused,
            ApiError::TooLarge,
            ApiError::Network,
            ApiError::BadResponse,
            ApiError::Io,
        ];
        for e in all {
            let text = e.to_string();
            assert!(text.starts_with("drive: ") && !text.contains("http") && !text.contains('/'), "{text}");
        }
    }

    #[test]
    fn synced_file_ignores_unknown_fields() {
        let list: Vec<SyncedFile> = serde_json::from_str(
            r#"[{"id":"a","name":null,"mimeType":"text/plain","extra":1},{"id":"b","trashed":true,"modifiedTime":"t"}]"#,
        )
        .unwrap_or_default();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, None);
        assert_eq!(list[0].mime_type.as_deref(), Some("text/plain"));
        assert!(!list[0].trashed && list[1].trashed);
        assert_eq!(list[1].modified_time.as_deref(), Some("t"));
    }
}
