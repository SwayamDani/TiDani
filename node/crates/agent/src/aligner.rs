// Calls to the running aligner's own API on 127.0.0.1, with the admin token it wrote. Only
// this agent reads that token; the app reaches these routes through the agent.

use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use std::time::Duration;

use crate::paths;

/// The aligner's management routes the app may reach through the agent (src/api/routes.py,
/// source_routes.py). Anything else is refused; adding and removing what's shared goes through
/// the agent's own /sources, which keeps the config in step.
const FORWARDED: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("POST", "/reindex"),
    ("GET", "/reindex/status"),
    ("GET", "/reindex/pending"),
    ("GET", "/swarmignore"),
    ("PUT", "/swarmignore"),
    ("GET", "/security/manifest"),
    ("GET", "/security/retag/status"),
    ("GET", "/security/tree"),
    ("GET", "/security/file"),
    ("POST", "/gdrive/sync"),
    ("POST", "/sources/ingest"),
    ("POST", "/sources/link"),
    ("GET", "/sources/links"),
    // What the node sends unasked (node_stats, node_profile, log watching): the owner's switches.
    ("GET", "/egress"),
    ("PUT", "/egress"),
];

pub fn forwardable(method: &str, path_and_query: &str) -> bool {
    let path = path_and_query.split('?').next().unwrap_or("");
    FORWARDED.iter().any(|(m, p)| *m == method && *p == path)
}

#[derive(Deserialize)]
struct Source {
    id: String,
    path: String,
}

#[derive(Clone)]
pub struct Aligner {
    base: String,
    http: reqwest::Client,
}

impl Aligner {
    pub fn on_port(port: u16) -> Self {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().expect("an HTTP client");
        Self { base: format!("http://127.0.0.1:{port}"), http }
    }

    fn call(&self, method: Method, path: &str) -> RequestBuilder {
        let req = self.http.request(method, format!("{}{path}", self.base));
        // An aligner that hasn't written one yet doesn't ask for one.
        match std::fs::read_to_string(paths::admin_token()).map(|t| t.trim().to_string()) {
            Ok(token) if !token.is_empty() => req.header("X-Admin-Token", token),
            _ => req,
        }
    }

    /// /health, or None while it isn't answering yet.
    pub async fn health(&self) -> Option<serde_json::Value> {
        let resp = self.call(Method::GET, "/health").timeout(Duration::from_secs(3)).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    async fn sources(&self) -> Result<Vec<Source>, String> {
        let resp = self.call(Method::GET, "/sources").send().await.map_err(|e| e.to_string())?;
        resp.error_for_status().map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())
    }

    pub async fn add_source(&self, path: &str) -> Result<(), String> {
        let resp = self
            .call(Method::POST, "/sources")
            .json(&serde_json::json!({ "path": path }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        Err(format!("The aligner refused {path} ({status}): {}", resp.text().await.unwrap_or_default()))
    }

    /// Read a registered source's files now. Adding a source only registers and watches it (the
    /// aligner reads nothing until asked), so without this a new folder's existing files would
    /// never be read until someone pressed "Read files again".
    pub async fn ingest_source(&self, path: &str) -> Result<(), String> {
        let resp = self
            .call(Method::POST, "/sources/ingest")
            .json(&serde_json::json!({ "path": path }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            return Ok(());
        }
        let status = resp.status();
        Err(format!("The aligner would not read {path} ({status}): {}", resp.text().await.unwrap_or_default()))
    }

    /// Stop sharing `path` there too: this is what removes its contents from the index.
    pub async fn remove_source(&self, path: &str) -> Result<(), String> {
        let id = self.sources().await?.into_iter().find(|s| s.path.replace('\\', "/") == path).map(|s| s.id);
        let Some(id) = id else { return Ok(()) };
        self.call(Method::DELETE, &format!("/sources/{id}"))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// One of the [`FORWARDED`] routes, answered as the aligner answered it.
    pub async fn forward(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, serde_json::Value), String> {
        let mut req = self.call(method, path_and_query);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.json().await.unwrap_or(serde_json::Value::Null);
        Ok((status, body))
    }
}

#[cfg(test)]
mod tests {
    use super::forwardable;

    #[test]
    fn only_the_management_routes_are_forwarded() {
        assert!(forwardable("POST", "/reindex"));
        assert!(forwardable("GET", "/reindex/status"));
        assert!(forwardable("GET", "/reindex/pending"));
        assert!(forwardable("GET", "/security/tree?path=/a"));
        assert!(forwardable("PUT", "/swarmignore"));
        assert!(forwardable("GET", "/egress"));
        assert!(forwardable("PUT", "/egress"));
        assert!(!forwardable("DELETE", "/egress"));
        assert!(!forwardable("POST", "/sources"));
        assert!(!forwardable("DELETE", "/sources/1"));
        assert!(!forwardable("POST", "/query"));
        assert!(!forwardable("GET", "/security/../query"));
        assert!(!forwardable("GET", "//evil.example/health"));
    }
}
