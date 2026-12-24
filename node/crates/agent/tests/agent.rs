// The supervisor tests, and what only they use, run on Unix (their fake aligner is a shell script).
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

// Runs the real binary against a temporary home and keychain service, and calls it as the app's
// main process does.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Agent {
    home: tempfile::TempDir,
    service: String,
    child: Child,
    port: u16,
    token: String,
    http: reqwest::Client,
    /// Started with `TIDANI_HEADLESS`: the device key is a file, so no keychain is needed.
    headless: bool,
}

/// `TIDANI_TEST_NO_KEYCHAIN` set to a non-empty value. CI sets it to "" on the runners that
/// do have a keychain, so an empty value means unset.
fn no_keychain() -> bool {
    std::env::var_os("TIDANI_TEST_NO_KEYCHAIN").is_some_and(|v| !v.is_empty())
}

fn command(home: &Path, service: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tidani-node-agent"));
    cmd.arg("serve")
        .env("SWARM_AGENT_HOME", home)
        .env("SWARM_KEYCHAIN_SERVICE", service)
        .env("SWARM_AGENT_PORT", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn handshake(home: &Path) -> PathBuf {
    home.join("agent").join("agent.json")
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Agent {
    fn start() -> Agent {
        Agent::start_env(&[])
    }

    fn start_env(env: &[(&str, &std::ffi::OsStr)]) -> Agent {
        let home = tempfile::tempdir().unwrap();
        let service = format!("tidani-agent-test-{}", uuid_like(home.path()));
        let mut cmd = command(home.path(), &service);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let child = cmd.spawn().unwrap();
        wait_for("agent.json", Duration::from_secs(10), || handshake(home.path()).exists());
        let info: Value = serde_json::from_str(&std::fs::read_to_string(handshake(home.path())).unwrap()).unwrap();
        Agent {
            port: info["port"].as_u64().unwrap() as u16,
            token: info["token"].as_str().unwrap().to_string(),
            child,
            home,
            service,
            http: reqwest::Client::new(),
            headless: env.iter().any(|(k, _)| *k == "TIDANI_HEADLESS"),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("http://127.0.0.1:{}{path}", self.port))
            .header("Authorization", format!("Bearer {}", self.token))
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        send(self.request(reqwest::Method::GET, path)).await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        send(self.request(reqwest::Method::POST, path).json(&body)).await
    }

    async fn state(&self) -> String {
        self.get("/status").await.1["state"].as_str().unwrap_or("").to_string()
    }

    /// Register this agent as a node. False, and a note, where there is no keychain to hold its
    /// device key (a headless Linux runner has no Secret Service): the caller skips its test.
    async fn register(&self) -> bool {
        // A runner whose keychain would wait for someone to unlock it says so, and skips
        // (a headless agent keeps its device key in a file, so it needs no keychain).
        if !self.headless && no_keychain() {
            eprintln!("skipped: TIDANI_TEST_NO_KEYCHAIN is set");
            return false;
        }
        // The device key must exist in the (test) keychain for the registration to be current.
        let (status, _) = self.get("/identity").await;
        if status != 200 {
            eprintln!("skipped: no keychain here to hold a device key (/identity answered {status})");
            return false;
        }
        let body = json!({
            "registration": {"node_id": "n1", "node_name": "pc", "orchestrator_id": "o1", "grant_issuer": "iss", "device_key": true},
            "server_url": "http://127.0.0.1:9",
        });
        let res = self.request(reqwest::Method::PUT, "/identity").json(&body).send().await.unwrap();
        assert_eq!(res.status(), 204);
        true
    }

    /// A fake aligner where the agent looks first for an installed one.
    #[cfg(unix)]
    fn install_aligner(&self, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let bin = self.home.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("aligner");
        // It counts as installed only from 1 MiB on, unless an _internal/ sits beside it.
        let padding = "#".repeat(100).repeat(11_000);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n{padding}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    async fn wait_for_state(&self, want: &str, timeout: Duration) {
        let start = Instant::now();
        loop {
            let state = self.state().await;
            if state == want {
                return;
            }
            assert!(start.elapsed() < timeout, "state is {state:?}, wanted {want:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
        // The device key it made, so tests leave nothing in the keychain.
        if self.headless || no_keychain() {
            return;
        }
        if let Ok(entry) = keyring::Entry::new(&self.service, "aligner_device_key") {
            entry.delete_password().ok();
        }
    }
}

fn uuid_like(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().to_string()
}

async fn send(req: reqwest::RequestBuilder) -> (u16, Value) {
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[cfg(unix)]
#[test]
fn agent_json_is_readable_by_this_user_only() {
    use std::os::unix::fs::PermissionsExt;
    let agent = Agent::start();
    let mode = std::fs::metadata(handshake(agent.home.path())).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let info: Value = serde_json::from_str(&std::fs::read_to_string(handshake(agent.home.path())).unwrap()).unwrap();
    assert_eq!(info["pid"].as_u64().unwrap() as u32, agent.child.id());
    assert!(info["token"].as_str().unwrap().len() >= 32);
}

#[tokio::test]
async fn a_call_needs_the_token_the_host_and_no_origin() {
    let agent = Agent::start();
    let url = format!("http://127.0.0.1:{}/status", agent.port);

    let wrong = agent.http.get(&url).header("Authorization", "Bearer nope").send().await.unwrap();
    assert_eq!(wrong.status(), 401);
    let none = agent.http.get(&url).send().await.unwrap();
    assert_eq!(none.status(), 401);

    let origin =
        agent.request(reqwest::Method::GET, "/status").header("Origin", "https://evil.example").send().await.unwrap();
    assert_eq!(origin.status(), 403);
    let host = agent.request(reqwest::Method::GET, "/status").header("Host", "evil.example").send().await.unwrap();
    assert_eq!(host.status(), 403);
    // Right host, wrong port: a rebinding page on another local port.
    let port = agent.request(reqwest::Method::GET, "/status").header("Host", "127.0.0.1:1").send().await.unwrap();
    assert_eq!(port.status(), 403);

    assert_eq!(agent.get("/status").await.0, 200);
}

#[tokio::test]
async fn a_fresh_home_is_not_set_up_and_cannot_start() {
    let agent = Agent::start();
    let (status, body) = agent.get("/status").await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "not_set_up");
    assert_eq!(agent.post("/start", json!({})).await.0, 409);
}

#[tokio::test]
async fn shared_paths_may_not_overlap_either_way_round() {
    let agent = Agent::start();
    let root = tempfile::tempdir().unwrap();
    let outer = root.path().join("outer");
    let inner = outer.join("inner");
    let other = root.path().join("other");
    for dir in [&inner, &other] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let path = |p: &Path| json!({ "path": p.to_string_lossy() });

    assert_eq!(agent.post("/sources", path(&inner)).await.0, 200);
    // Contains one that is shared.
    assert_eq!(agent.post("/sources", path(&outer)).await.0, 409);
    assert_eq!(agent.post("/sources", path(&other)).await.0, 200);
    let (_, listed) = agent.get("/sources").await;
    assert_eq!(listed.as_array().unwrap().len(), 2);

    assert_eq!(send(agent.request(reqwest::Method::DELETE, "/sources").json(&path(&inner))).await.0, 204);
    // Now the other way round: inside one that is shared.
    assert_eq!(agent.post("/sources", path(&outer)).await.0, 200);
    assert_eq!(agent.post("/sources", path(&inner)).await.0, 409);
    assert_eq!(agent.post("/sources", path(&outer)).await.0, 409);

    assert_eq!(send(agent.request(reqwest::Method::DELETE, "/sources").json(&path(&outer))).await.0, 204);
    assert_eq!(agent.get("/sources").await.1.as_array().unwrap().len(), 1);
    assert_eq!(send(agent.request(reqwest::Method::DELETE, "/sources").json(&path(&outer))).await.0, 404);
    assert_eq!(agent.post("/sources", path(&root.path().join("missing"))).await.0, 409);
}

#[tokio::test]
async fn the_identity_needs_every_field_and_then_the_computer_is_set_up() {
    let agent = Agent::start();
    let put = |body: Value| agent.request(reqwest::Method::PUT, "/identity").json(&body).send();

    // The wrong shape is the framework's 422; a registration missing a field is the agent's.
    assert_eq!(put(json!({"registration": {"node_id": "n1"}})).await.unwrap().status(), 422);
    assert_eq!(
        put(json!({"registration": {"node_id": "n1"}, "server_url": "http://127.0.0.1:9"})).await.unwrap().status(),
        422
    );
    let full =
        json!({"node_id": "n1", "node_name": "pc", "orchestrator_id": "o1", "grant_issuer": "iss", "device_key": true});
    assert_eq!(put(json!({"registration": full, "server_url": "http://example.com"})).await.unwrap().status(), 422);
    assert_eq!(agent.state().await, "not_set_up");

    assert_eq!(put(json!({"registration": full, "server_url": "http://127.0.0.1:9"})).await.unwrap().status(), 204);
    let (_, status) = agent.get("/status").await;
    assert_ne!(status["state"], "not_set_up");
    assert_eq!(status["name"], "pc");
    assert_eq!(status["server_url"], "http://127.0.0.1:9");
}

#[tokio::test]
async fn only_the_management_routes_reach_the_aligner() {
    let agent = Agent::start();
    assert_eq!(agent.post("/aligner/query", json!({})).await.0, 404);
    assert_eq!(agent.get("/aligner/query").await.0, 404);
    // A listed route, with nothing running.
    assert_eq!(agent.get("/aligner/health").await.0, 503);
    // The route is listed for GET only.
    assert_eq!(agent.post("/aligner/health", json!({})).await.0, 404);
}

#[tokio::test]
async fn a_second_agent_in_the_same_home_exits_at_once() {
    let agent = Agent::start();
    let mut second = command(agent.home.path(), "tidani-agent-test-second").spawn().unwrap();
    wait_for("the second agent to exit", Duration::from_secs(5), || second.try_wait().unwrap().is_some());
    assert!(second.wait().unwrap().success());
    // The first is untouched, and still the one in agent.json.
    assert_eq!(agent.get("/status").await.0, 200);
}

#[tokio::test]
async fn quit_ends_the_process_and_removes_agent_json() {
    let mut agent = Agent::start();
    assert_eq!(agent.post("/quit", json!({})).await.0, 204);
    wait_for("the agent to exit", Duration::from_secs(10), || agent.child.try_wait().unwrap().is_some());
    assert!(agent.child.wait().unwrap().success());
    assert!(!handshake(agent.home.path()).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn an_aligner_the_server_refused_is_revoked() {
    let agent = Agent::start();
    agent.install_aligner("exit 77");
    if !agent.register().await {
        return;
    }
    assert_eq!(agent.post("/start", json!({})).await.0, 204);
    agent.wait_for_state("revoked", Duration::from_secs(10)).await;
    // Not restarted: it stays revoked.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(agent.state().await, "revoked");
}

#[cfg(unix)]
#[tokio::test]
async fn an_aligner_that_keeps_crashing_is_given_up_on_after_three_restarts() {
    let agent = Agent::start();
    // One line per start, so the restarts can be counted (not the agent's `secrets-protocol`
    // question, which it asks once per binary).
    let counter = agent.home.path().join("starts");
    agent.install_aligner(&format!(
        "[ \"$1\" = secrets-protocol ] && exit 2\necho x >> '{}'\nexit 1",
        counter.display()
    ));
    if !agent.register().await {
        return;
    }
    assert_eq!(agent.post("/start", json!({})).await.0, 204);
    agent.wait_for_state("failed", Duration::from_secs(25)).await;
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 4);
    let (_, status) = agent.get("/status").await;
    assert!(status["message"].as_str().unwrap().contains("keeps stopping"));
    assert_eq!(agent.post("/stop", json!({})).await.0, 204);
}

// ---- the aligner control additions ----

/// The agent binary as a one-shot command in a fresh home, with no keychain (file secrets).
fn cli(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tidani-node-agent"))
        .args(args)
        .env("SWARM_AGENT_HOME", home)
        .env("TIDANI_HEADLESS", "1")
        .env("SWARM_KEYCHAIN_SERVICE", "tidani-agent-test-never-used")
        .output()
        .unwrap()
}

fn out(o: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// A one-answer HTTP server. Returns its URL and a channel with the request body it got.
fn mock_server(status: u16, body: &str) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (tx, rx) = std::sync::mpsc::channel();
    let body = body.to_string();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let (head_end, len) = loop {
            let n = conn.read(&mut chunk).unwrap();
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map(|v| v.trim().parse::<usize>().unwrap())
                    .unwrap_or(0);
                break (i + 4, len);
            }
        };
        while buf.len() < head_end + len {
            let n = conn.read(&mut chunk).unwrap();
            buf.extend_from_slice(&chunk[..n]);
        }
        let request = String::from_utf8_lossy(&buf).to_string();
        tx.send(request).ok();
        let reply = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        conn.write_all(reply.as_bytes()).unwrap();
    });
    (url, rx)
}

#[tokio::test]
async fn status_names_the_aligner_and_the_new_setting() {
    let agent = Agent::start();
    let (_, s) = agent.get("/status").await;
    assert_eq!(s["start_with_app"], true);
    assert_eq!(s["keep_sharing"], true);
    assert!(s.get("aligner_path").is_some() && s.get("aligner_built").is_some());
    if let Some(built) = s["aligner_built"].as_str() {
        assert!(built.ends_with('Z') && built.contains('T'), "{built}");
        assert!(s["aligner_path"].as_str().is_some());
    }
}

/// The fake aligner is a shell script, so this runs on Unix only.
#[cfg(unix)]
#[tokio::test]
async fn the_newest_aligner_is_the_one_reported() {
    let agent = Agent::start();
    agent.install_aligner("exit 0");
    let (_, s) = agent.get("/status").await;
    assert_eq!(s["aligner_path"].as_str().unwrap(), agent.home.path().join("bin").join("aligner").to_string_lossy());
}

#[tokio::test]
async fn settings_are_read_and_changed_either_or_both() {
    let agent = Agent::start();
    let put = |body: Value| agent.request(reqwest::Method::PUT, "/settings").json(&body).send();
    assert_eq!(agent.get("/settings").await.1, json!({"keep_sharing": true, "start_with_app": true}));
    assert_eq!(put(json!({"start_with_app": false})).await.unwrap().status(), 204);
    assert_eq!(agent.get("/settings").await.1, json!({"keep_sharing": true, "start_with_app": false}));
    assert_eq!(put(json!({"keep_sharing": false})).await.unwrap().status(), 204);
    assert_eq!(agent.get("/settings").await.1, json!({"keep_sharing": false, "start_with_app": false}));
    assert_eq!(put(json!({"keep_sharing": true, "start_with_app": true})).await.unwrap().status(), 204);
    assert_eq!(agent.get("/status").await.1["start_with_app"], true);
}

#[tokio::test]
async fn an_old_config_file_loads() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("app-config.json"),
        r#"{"server_url":"https://x.example","role":null,"activated":false,"orchestrator_id":null,"user_role":null}"#,
    )
    .unwrap();
    let service = "tidani-agent-test-old-config";
    let mut child = command(home.path(), service).spawn().unwrap();
    wait_for("agent.json", Duration::from_secs(10), || handshake(home.path()).exists());
    let info: Value = serde_json::from_str(&std::fs::read_to_string(handshake(home.path())).unwrap()).unwrap();
    let res = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/settings", info["port"]))
        .header("Authorization", format!("Bearer {}", info["token"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.json::<Value>().await.unwrap(), json!({"keep_sharing": true, "start_with_app": true}));
    child.kill().ok();
    child.wait().ok();
}

#[tokio::test]
async fn app_opened_does_nothing_when_not_set_up() {
    let agent = Agent::start();
    assert_eq!(agent.post("/app-opened", json!({})).await, (200, json!({"started": false})));
}

#[cfg(unix)]
#[tokio::test]
async fn app_opened_starts_a_stopped_set_up_computer_unless_the_setting_is_off() {
    let agent = Agent::start();
    agent.install_aligner("sleep 30");
    if !agent.register().await {
        return;
    }
    assert_eq!(agent.state().await, "stopped");
    let put = |body: Value| agent.request(reqwest::Method::PUT, "/settings").json(&body).send();
    put(json!({"start_with_app": false})).await.unwrap();
    assert_eq!(agent.post("/app-opened", json!({})).await.1, json!({"started": false}));
    assert_eq!(agent.state().await, "stopped");
    put(json!({"start_with_app": true})).await.unwrap();
    assert_eq!(agent.post("/app-opened", json!({})).await.1, json!({"started": true}));
    assert_ne!(agent.state().await, "stopped");
    // Already sharing: nothing to do.
    assert_eq!(agent.post("/app-opened", json!({})).await.1, json!({"started": false}));
    assert_eq!(agent.post("/stop", json!({})).await.0, 204);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn autostart_is_detected_and_switched_without_touching_the_real_systemd() {
    use std::os::unix::fs::PermissionsExt;
    let tools = tempfile::tempdir().unwrap();
    let fake = tools.path().join("systemctl");
    std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let xdg = tempfile::tempdir().unwrap();
    let path = format!("{}:{}", tools.path().display(), std::env::var("PATH").unwrap_or_default());
    let agent = Agent::start_env(&[("PATH", path.as_ref()), ("XDG_CONFIG_HOME", xdg.path().as_os_str())]);

    assert_eq!(agent.get("/autostart").await, (200, json!({"enabled": false})));
    assert_eq!(agent.post("/autostart", json!({"enabled": true})).await, (200, json!({"enabled": true})));
    let unit = xdg.path().join("systemd/user/tidani-node-agent.service");
    let text = std::fs::read_to_string(&unit).unwrap();
    assert!(text.contains(" serve\n") && text.contains("ExecStart="));
    assert_eq!(agent.get("/autostart").await.1, json!({"enabled": true}));
    // Twice is the same.
    assert_eq!(agent.post("/autostart", json!({"enabled": true})).await.0, 200);
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), text);
    assert_eq!(agent.post("/autostart", json!({"enabled": false})).await, (200, json!({"enabled": false})));
    assert!(!unit.exists());
    assert_eq!(agent.get("/autostart").await.1, json!({"enabled": false}));
}

#[test]
fn enroll_stores_the_identity_and_a_private_device_key() {
    let home = tempfile::tempdir().unwrap();
    let reply = r#"{"orchestrator_id":"o1","grant_issuer":"iss","node_id":"n9","node_name":"srv","device_key":true}"#;
    let (url, rx) = mock_server(200, reply);
    let o = cli(home.path(), &["enroll", "--server-url", &url, "--key", "k-123", "--name", "srv"]);
    assert!(o.status.success(), "{}", out(&o));
    let request = rx.recv().unwrap();
    assert!(request.starts_with("POST /aligner/enroll "), "{request}");
    let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["key"], "k-123");
    assert_eq!(body["node_name"], "srv");
    assert!(body["device_public_key"].as_str().unwrap().len() >= 40);

    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("app-config.json")).unwrap()).unwrap();
    assert_eq!(config["node_id"], "n9");
    assert_eq!(config["orchestrator_id"], "o1");
    assert_eq!(config["sharing"], true);
    assert_eq!(config["keep_sharing"], true);
    assert_eq!(config["secret_store"], "file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let key = home.path().join("agent").join("secrets").join("aligner_device_key");
        assert_eq!(std::fs::metadata(key).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn enroll_says_why_the_server_refused() {
    let home = tempfile::tempdir().unwrap();
    let (url, _rx) = mock_server(403, r#"{"detail":"Your plan allows 1 server"}"#);
    let o = cli(home.path(), &["enroll", "--server-url", &url, "--key", "k", "--name", "srv"]);
    assert!(!o.status.success());
    assert!(out(&o).contains("Your plan allows 1 server"), "{}", out(&o));
    assert!(
        !home.path().join("app-config.json").exists()
            || !std::fs::read_to_string(home.path().join("app-config.json")).unwrap().contains("\"node_id\": \"n")
    );
}

#[test]
fn the_sources_command_edits_the_config_with_the_same_overlap_rules() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let outer = root.path().join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    let (outer_s, inner_s) = (outer.to_str().unwrap(), inner.to_str().unwrap());

    assert!(cli(home.path(), &["sources", "add", inner_s]).status.success());
    let refused = cli(home.path(), &["sources", "add", outer_s]);
    assert!(!refused.status.success());
    assert!(out(&refused).contains("already shared"), "{}", out(&refused));
    let listed = cli(home.path(), &["sources", "list"]);
    assert!(out(&listed).contains("inner") && !out(&listed).contains("outer\n"));
    assert!(home.path().join("aligner").join("sources.json").exists());
    assert!(cli(home.path(), &["sources", "remove", inner_s]).status.success());
    assert!(!cli(home.path(), &["sources", "remove", inner_s]).status.success());
    assert_eq!(out(&cli(home.path(), &["sources", "list"])).trim(), "");
}

#[tokio::test]
async fn the_sources_command_goes_through_a_running_agent() {
    let agent = Agent::start();
    let dir = tempfile::tempdir().unwrap();
    let home = agent.home.path().to_path_buf();
    let d = dir.path().to_str().unwrap().to_string();
    let o = tokio::task::spawn_blocking(move || cli(&home, &["sources", "add", &d])).await.unwrap();
    assert!(o.status.success(), "{}", out(&o));
    assert_eq!(agent.get("/sources").await.1.as_array().unwrap().len(), 1);
}

#[test]
fn status_works_without_a_running_agent() {
    let home = tempfile::tempdir().unwrap();
    let o = cli(home.path(), &["status"]);
    assert!(o.status.success(), "{}", out(&o));
    let text = out(&o);
    assert!(
        text.contains("state:")
            && text.contains("aligner:")
            && text.contains("autostart:")
            && text.contains("sources:"),
        "{text}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn install_system_prints_the_unit_and_the_commands() {
    // As root it would really write /etc: skip there.
    if std::env::var("USER").is_ok_and(|u| u == "root") {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let o = cli(home.path(), &["install", "--system"]);
    let text = out(&o);
    assert!(o.status.success(), "{text}");
    assert!(text.contains("WantedBy=multi-user.target") || text.contains("Wrote /etc/systemd/system"), "{text}");
    assert!(text.contains("systemctl enable --now tidani-node-agent") && text.contains("enable-linger"), "{text}");
}

/// The Rust node gets its secrets on stdin: none in its environment or arguments. Headless, so
/// the storage key and the device key are files under the test home (no keychain needed).
#[cfg(unix)]
#[tokio::test]
async fn the_node_gets_its_secrets_on_stdin_never_in_its_environment() {
    let agent = Agent::start_env(&[("TIDANI_HEADLESS", std::ffi::OsStr::new("1"))]);
    let out = agent.home.path().join("seen");
    std::fs::create_dir_all(&out).unwrap();
    let o = out.display();
    agent.install_aligner(&format!(
        "if [ \"$1\" = secrets-protocol ]; then echo tidani-secrets/1; exit 0; fi\n\
         env > '{o}/env'\necho \"$@\" > '{o}/args'\nIFS= read -r line\nprintf '%s\\n' \"$line\" > '{o}/stdin.tmp'\n\
         mv '{o}/stdin.tmp' '{o}/stdin'\nsleep 30"
    ));
    assert!(agent.register().await, "headless registration keeps the device key in a file");
    assert_eq!(agent.post("/start", json!({})).await.0, 204);
    wait_for("the secrets line", Duration::from_secs(15), || out.join("stdin").exists());
    let line = std::fs::read_to_string(out.join("stdin")).unwrap();
    let env = std::fs::read_to_string(out.join("env")).unwrap();
    let args = std::fs::read_to_string(out.join("args")).unwrap();
    assert!(line.starts_with("tidani-secrets/1 storage="), "{line}");
    let storage = line.split(' ').find_map(|p| p.strip_prefix("storage=")).unwrap().trim();
    let device = line.split(' ').find_map(|p| p.strip_prefix("device=")).unwrap().trim();
    assert_eq!(storage.len(), 43, "32 bytes of base64url");
    assert!(!device.is_empty());
    for secret in [storage, device] {
        assert!(!env.contains(secret), "a secret is in the aligner's environment");
        assert!(!args.contains(secret), "a secret is in the aligner's arguments");
    }
    assert!(!env.contains("SWARM_DEVICE_KEY"));
    assert!(args.contains("--secrets-stdin"));
    // The key it handed over is the one it keeps (headless: a 0600 file), made once.
    let kept = agent.home.path().join("agent").join("secrets").join("aligner_storage_key");
    assert_eq!(std::fs::read_to_string(&kept).unwrap().trim(), storage);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
    // The aligner's log directory is this user's only.
    let log = agent.home.path().join("logs");
    assert_eq!(std::fs::metadata(&log).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(agent.post("/stop", json!({})).await.0, 204);
}

/// An aligner that does not answer `secrets-protocol` (the Python one) is started as before.
#[cfg(unix)]
#[tokio::test]
async fn an_old_aligner_still_gets_the_device_key_the_old_way() {
    let agent = Agent::start_env(&[("TIDANI_HEADLESS", std::ffi::OsStr::new("1"))]);
    let out = agent.home.path().join("seen");
    std::fs::create_dir_all(&out).unwrap();
    let o = out.display();
    agent.install_aligner(&format!(
        "if [ \"$1\" = secrets-protocol ]; then exit 2; fi\nenv > '{o}/env.tmp'\nmv '{o}/env.tmp' '{o}/env'\nsleep 30"
    ));
    assert!(agent.register().await);
    assert_eq!(agent.post("/start", json!({})).await.0, 204);
    wait_for("the environment", Duration::from_secs(15), || out.join("env").exists());
    assert!(std::fs::read_to_string(out.join("env")).unwrap().contains("SWARM_DEVICE_KEY="));
    // No storage key is made for an aligner that cannot use it.
    assert!(!agent.home.path().join("agent").join("secrets").join("aligner_storage_key").exists());
    assert_eq!(agent.post("/stop", json!({})).await.0, 204);
}
