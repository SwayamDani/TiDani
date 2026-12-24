// Keeps this computer's aligner running while it should be sharing. Before each start the node's
// registration is checked with /aligner/verify; a refused one is reported as `revoked`, and the
// app, which holds the person's sign-in, registers it again and asks for a start.
//
// A crash is restarted up to three times. Exit code 77 is the aligner saying the server refused
// the node (relay/client.py, EXIT_ACCESS_REVOKED): not a crash, and starting it again with the
// same identity would only be refused again, so that too is `revoked`.

use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{oneshot, Mutex};

use crate::aligner::Aligner;
use crate::config::AppConfig;
use crate::{device, paths, process, sources};

const EXIT_ACCESS_REVOKED: i32 = 77;
const MAX_RESTARTS: u32 = 3;
/// How often a running node asks the server whether it still holds it. The aligner leaves the
/// mesh when an admin removes its node, but keeps running: only this notices.
const VERIFY_EVERY: Duration = Duration::from_secs(60);
/// aligner.log is started afresh past this.
const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Stopped,
    /// Checking the registration, or the process is up and not answering yet.
    Starting,
    Running {
        port: u16,
    },
    /// The server refused this node: it must be registered again.
    Revoked,
    Failed(String),
}

struct Inner {
    phase: Phase,
    /// Tells the running process's watcher to stop it; it answers on the sender it's given.
    stop: Option<oneshot::Sender<oneshot::Sender<()>>>,
    /// Bumped by every start and stop, so an old watcher's news is ignored.
    generation: u64,
}

#[derive(Clone)]
pub struct Supervisor(Arc<Mutex<Inner>>);

/// What the app shows about this computer (platform's NodeStatus).
#[derive(Debug, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    NotSetUp,
    Stopped,
    Starting {
        detail: Option<String>,
    },
    Sharing {
        /// `indexing` while it reads what's shared, else `ready`.
        phase: String,
        /// Why the workspace can't reach it, in words to show as they are (`relay_problem`).
        problem: Option<String>,
    },
    Revoked,
    Failed {
        message: String,
    },
}

impl Supervisor {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Inner { phase: Phase::Stopped, stop: None, generation: 0 })))
    }

    pub async fn status(&self) -> Status {
        let phase = self.0.lock().await.phase.clone();
        if !matches!(phase, Phase::Running { .. }) && !device::registered(&AppConfig::load()) {
            return Status::NotSetUp;
        }
        match phase {
            Phase::Stopped => Status::Stopped,
            Phase::Starting => Status::Starting { detail: None },
            Phase::Revoked => Status::Revoked,
            Phase::Failed(message) => Status::Failed { message },
            Phase::Running { port } => match Aligner::on_port(port).health().await {
                None => Status::Starting { detail: None },
                Some(h) if h["phase"] == "loading_model" => {
                    Status::Starting { detail: Some("loading_model".to_string()) }
                }
                Some(h) => Status::Sharing {
                    phase: h["phase"].as_str().unwrap_or("ready").to_string(),
                    problem: h["relay_problem"]["detail"].as_str().map(str::to_string),
                },
            },
        }
    }

    /// The running aligner, if there is one.
    pub async fn aligner(&self) -> Option<Aligner> {
        match self.0.lock().await.phase {
            Phase::Running { port } => Some(Aligner::on_port(port)),
            _ => None,
        }
    }

    /// Start sharing, and keep at it until asked to stop (even across the agent restarting).
    pub async fn start(&self) -> Result<(), String> {
        AppConfig::update(|c| c.sharing = true)?;
        let generation = {
            let mut inner = self.0.lock().await;
            if matches!(inner.phase, Phase::Starting | Phase::Running { .. }) {
                return Ok(());
            }
            inner.generation += 1;
            inner.phase = Phase::Starting;
            inner.generation
        };
        self.launch(generation, 0).await;
        Ok(())
    }

    /// Stop sharing until asked to start again.
    pub async fn stop(&self) -> Result<(), String> {
        AppConfig::update(|c| c.sharing = false)?;
        self.halt(Phase::Stopped).await;
        Ok(())
    }

    /// Stop the process, and leave `sharing` for the next start: the agent exiting, or the app
    /// closing with "Keep sharing" off.
    pub async fn pause(&self) {
        self.halt(Phase::Stopped).await;
    }

    /// Stop the process and land in `phase`, leaving `sharing` as it is.
    async fn halt(&self, phase: Phase) {
        let stop = {
            let mut inner = self.0.lock().await;
            inner.generation += 1;
            inner.phase = phase;
            inner.stop.take()
        };
        if let Some(stop) = stop {
            let (done_tx, done_rx) = oneshot::channel();
            if stop.send(done_tx).is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(8), done_rx).await;
            }
        }
    }

    /// Start the process for `generation` and watch it.
    async fn launch(&self, generation: u64, restarts: u32) {
        if let Some((child, stop)) = self.spawn_for(generation).await {
            let this = self.clone();
            tokio::spawn(async move { this.watch(child, stop, generation, restarts).await });
        }
    }

    /// Check the registration and start the process, unless `generation` has passed.
    async fn spawn_for(&self, generation: u64) -> Option<(Child, Stop)> {
        let outcome = prepare().await;
        let mut inner = self.0.lock().await;
        if inner.generation != generation {
            return None;
        }
        let started = match outcome {
            Prepared::Ready(env) => free_port().and_then(|port| {
                process::spawn_aligner(port, &AppConfig::sources_json_path(), &env).map(|child| (port, child))
            }),
            Prepared::Revoked => {
                inner.phase = Phase::Revoked;
                return None;
            }
            Prepared::Failed(message) => Err(message),
        };
        let (port, mut child) = match started {
            Ok(started) => started,
            Err(e) => {
                inner.phase = Phase::Failed(e);
                return None;
            }
        };
        log_output(&mut child);
        AppConfig::update(|c| c.aligner_port = Some(port)).ok();
        let (stop_tx, stop_rx) = oneshot::channel();
        inner.stop = Some(stop_tx);
        inner.phase = Phase::Running { port };
        eprintln!("node-agent: the aligner started on port {port}");
        Some((child, stop_rx))
    }

    /// Wait for the process to exit or be stopped, and start it again after a crash.
    async fn watch(&self, mut child: Child, mut stop: Stop, generation: u64, mut restarts: u32) {
        loop {
            let status = loop {
                tokio::select! {
                    status = child.wait() => break status.ok(),
                    done = &mut stop => {
                        process::stop(&mut child).await;
                        if let Ok(done) = done {
                            let _ = done.send(());
                        }
                        return;
                    }
                    () = tokio::time::sleep(VERIFY_EVERY) => {
                        // Not answering (offline) is no reason to stop.
                        if device::verify(&AppConfig::load()).await != Some(false) {
                            continue;
                        }
                        let mut inner = self.0.lock().await;
                        if inner.generation != generation {
                            return;
                        }
                        eprintln!("node-agent: the server no longer holds this node");
                        inner.stop = None;
                        inner.phase = Phase::Revoked;
                        drop(inner);
                        process::stop(&mut child).await;
                        return;
                    }
                }
            };
            let code = status.and_then(|s| s.code());
            eprintln!("node-agent: the aligner exited ({code:?})");
            {
                let mut inner = self.0.lock().await;
                if inner.generation != generation {
                    return;
                }
                inner.stop = None;
                if code == Some(EXIT_ACCESS_REVOKED) {
                    inner.phase = Phase::Revoked;
                    return;
                }
                if restarts >= MAX_RESTARTS {
                    inner.phase =
                        Phase::Failed("The aligner keeps stopping. See ~/.swarm/logs/aligner.log.".to_string());
                    return;
                }
                inner.phase = Phase::Starting;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some((next, next_stop)) = self.spawn_for(generation).await else { return };
            (child, stop) = (next, next_stop);
            restarts += 1;
        }
    }
}

/// How `halt` asks a watcher to stop its process, and hears that it has.
type Stop = oneshot::Receiver<oneshot::Sender<()>>;

enum Prepared {
    Ready(process::NodeEnv),
    Revoked,
    Failed(String),
}

/// What the aligner needs to start: a current registration the server still holds, and the
/// sources it serves. The server not answering is no reason to stay stopped.
async fn prepare() -> Prepared {
    let config = AppConfig::load();
    if !device::registered(&config) {
        return Prepared::Failed("Set this computer up first.".to_string());
    }
    if !device::registration_current(&config) || device::verify(&config).await == Some(false) {
        return Prepared::Revoked;
    }
    if let Err(e) = sources::write_file(&config.aligner_sources) {
        return Prepared::Failed(e);
    }
    Prepared::Ready(process::NodeEnv {
        server_url: config.server_url.trim_end_matches('/').to_string(),
        node_name: config.node_name.unwrap_or_else(|| "node".to_string()),
        node_id: config.node_id.unwrap_or_default(),
        org_id: config.orchestrator_id.unwrap_or_default(),
        grant_issuer: config.grant_issuer.unwrap_or_default(),
        device_key: device::stored_seed().unwrap_or_default(),
    })
}

fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("No free port: {e}"))?;
    Ok(listener.local_addr().map_err(|e| e.to_string())?.port())
}

/// The aligner's output, appended to ~/.swarm/logs/aligner.log.
fn log_output(child: &mut Child) {
    let path = paths::logs_dir().join("aligner.log");
    // The log holds local-only fields (paths, error detail): this user only.
    secrets::perms::create_private_dir(&paths::logs_dir()).ok();
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        std::fs::rename(&path, path.with_extension("log.1")).ok();
        secrets::perms::private_file(&path.with_extension("log.1")).ok();
    }
    let file = Arc::new(Mutex::new(None::<tokio::fs::File>));
    let lines = |reader: Box<dyn tokio::io::AsyncRead + Unpin + Send>| {
        let (file, path) = (file.clone(), path.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut file = file.lock().await;
                if file.is_none() {
                    *file = secrets::perms::open_private(&path, std::fs::OpenOptions::new().create(true).append(true))
                        .ok()
                        .map(tokio::fs::File::from_std);
                }
                if let Some(f) = file.as_mut() {
                    f.write_all(format!("{line}\n").as_bytes()).await.ok();
                }
            }
        });
    };
    if let Some(out) = child.stdout.take() {
        lines(Box::new(out));
    }
    if let Some(err) = child.stderr.take() {
        lines(Box::new(err));
    }
}
