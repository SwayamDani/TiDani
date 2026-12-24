// TiDani's node agent: runs this computer's aligner whether or not the app is open, and answers
// the app on 127.0.0.1 (plan section 6). It never holds the person's sign-in.
//
//   tidani-node-agent serve       run; exits at once if one is already running
//   tidani-node-agent install     start at login
//   tidani-node-agent uninstall   stop starting at login
//   tidani-node-agent install --system   a systemd system unit for a server (Linux)
//   tidani-node-agent enroll --server-url <url> --key <key> --name <name>
//   tidani-node-agent sources add <path> | remove <path> | list
//   tidani-node-agent status
//   --headless (or TIDANI_HEADLESS=1) keeps secrets in a 0600 file, not the OS keychain

// No console window when Windows starts it at login.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod aligner;
mod cli;
mod config;
mod device;
mod keychain;
mod login;
mod paths;
mod process;
mod server;
mod sources;
mod supervisor;

use std::io::Write;
use std::sync::Arc;

use config::AppConfig;
use server::Agent;
use supervisor::Supervisor;

/// What the app reads to reach the agent: written once listening, removed on the way out.
#[derive(serde::Serialize)]
struct Handshake<'a> {
    port: u16,
    token: &'a str,
    pid: u32,
    version: &'a str,
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--headless") {
        args.remove(i);
        std::env::set_var("TIDANI_HEADLESS", "1");
    }
    let command = args.first().cloned().unwrap_or_default();
    let rest = args.get(1..).unwrap_or(&[]);
    let result =
        match command.as_str() {
            "serve" => serve(),
            "install" if rest.iter().any(|a| a == "--system") => login::install_system(),
            "install" => login::install(),
            "uninstall" => login::uninstall(),
            "enroll" => cli::enroll(rest),
            "sources" => cli::sources_cmd(rest),
            "status" => cli::status(),
            _ => Err("usage: tidani-node-agent serve | install [--system] | uninstall | enroll | sources | status"
                .to_string()),
        };
    if let Err(e) = result {
        eprintln!("tidani-node-agent: {e}");
        std::process::exit(1);
    }
}

fn random_token() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new().fill(&mut bytes).map_err(|_| "No randomness".to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write `content` where only this user can read it, all at once.
fn write_private(path: &std::path::Path, content: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp).map_err(|e| e.to_string())?;
    file.write_all(content).map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn serve() -> Result<(), String> {
    let dir = paths::agent_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // One agent per user: the lock is held for as long as this process lives.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("agent.lock"))
        .map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        eprintln!("tidani-node-agent: already running");
        return Ok(());
    }

    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let port: u16 = std::env::var("SWARM_AGENT_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(0);
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let token = random_token()?;
        let agent = Arc::new(Agent {
            supervisor: Supervisor::new(),
            token: token.clone(),
            host: format!("127.0.0.1:{port}"),
            quit: tokio::sync::Notify::new(),
        });

        let handshake = dir.join("agent.json");
        let body = serde_json::to_vec(&Handshake {
            port,
            token: &token,
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION"),
        })
        .map_err(|e| e.to_string())?;
        write_private(&handshake, &body)?;
        eprintln!("tidani-node-agent: listening on 127.0.0.1:{port}");

        // Sharing when the agent last stopped, and allowed to without the app: carry on.
        let config = AppConfig::load();
        if config.sharing && config.keep_sharing && device::registered(&config) {
            agent.supervisor.start().await.ok();
        }

        let app = server::router(agent.clone());
        let shutdown = {
            let agent = agent.clone();
            async move {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminated() => {}
                    _ = agent.quit.notified() => {}
                }
            }
        };
        let served = axum::serve(listener, app).with_graceful_shutdown(shutdown).await.map_err(|e| e.to_string());
        // Leave `sharing` as it was, so the next start carries on.
        agent.supervisor.pause().await;
        std::fs::remove_file(&handshake).ok();
        drop(lock);
        served
    })
}

#[cfg(unix)]
async fn terminated() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut sig) => {
            sig.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn terminated() {
    std::future::pending::<()>().await
}
