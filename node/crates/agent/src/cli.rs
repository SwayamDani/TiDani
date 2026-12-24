// The command line for a computer with no desktop app: enroll it with a key, manage what it
// shares, see how it is, install it as a system service. Where an agent is running these ask it
// over its API (so the running aligner updates live); otherwise they edit the same files.

use serde_json::{json, Value};
use std::path::Path;

use crate::config::AppConfig;
use crate::{device, login, paths, process, sources};

/// A running agent, found through agent.json.
struct Running {
    port: u16,
    token: String,
}

impl Running {
    /// Some only if the agent in agent.json answers: a file left by a crash is not one.
    async fn find() -> Option<Running> {
        let info: Value =
            serde_json::from_str(&std::fs::read_to_string(paths::agent_dir().join("agent.json")).ok()?).ok()?;
        let running = Running { port: info["port"].as_u64()? as u16, token: info["token"].as_str()?.to_string() };
        let (status, _) = running.call(reqwest::Method::GET, "/health", None).await.ok()?;
        (status == 200).then_some(running)
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<(u16, Value), String> {
        let mut req = reqwest::Client::new()
            .request(method, format!("http://127.0.0.1:{}{path}", self.port))
            .header("Authorization", format!("Bearer {}", self.token))
            .timeout(std::time::Duration::from_secs(60));
        if let Some(body) = body {
            req = req.json(&body);
        }
        let res = req.send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|e| e.to_string())?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }
}

/// The value after `--flag`, or the one in `--flag=value`.
fn flag(args: &[String], name: &str) -> Option<String> {
    let eq = format!("{name}=");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(&eq) {
            return Some(v.to_string());
        }
    }
    None
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Runtime::new().map_err(|e| e.to_string())
}

/// `enroll --server-url <https url> --key <key> --name <name>`
pub fn enroll(args: &[String]) -> Result<(), String> {
    let server_url = flag(args, "--server-url")
        .ok_or("usage: tidani-node-agent enroll --server-url <url> --key <key> --name <name>")?;
    let key = flag(args, "--key").ok_or("enroll needs --key <enrollment key>")?;
    let name = flag(args, "--name").or_else(crate::server::hostname).ok_or("enroll needs --name <node name>")?;
    let server_url = server_url.trim_end_matches('/').to_string();
    let public = device::public_key().map_err(|e| format!("Could not make this computer's device key: {e}"))?;
    runtime()?.block_on(async {
        let res = reqwest::Client::new()
            .post(format!("{server_url}/aligner/enroll"))
            .json(&json!({ "key": key, "node_name": name, "device_public_key": public }))
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| format!("Could not reach {server_url}: {e}"))?;
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            let why = body["detail"].as_str().map(str::to_string).unwrap_or_else(|| format!("the server answered {status}"));
            return Err(format!("Enrollment refused: {why}"));
        }
        device::store_identity(&body, &server_url)?;
        AppConfig::update(|c| {
            c.sharing = true;
            c.keep_sharing = true;
        })?;
        println!("Enrolled as \"{}\". It will share once the agent runs.", body["node_name"].as_str().unwrap_or(&name));
        // An agent already running picks it up now.
        if let Some(agent) = Running::find().await {
            match agent.call(reqwest::Method::POST, "/start", None).await {
                Ok((204, _)) => println!("The running agent has started sharing."),
                _ => println!("The running agent did not start: restart it."),
            }
        } else {
            println!("Start it with `tidani-node-agent serve`, or install it as a service (`tidani-node-agent install --system`).");
        }
        Ok(())
    })
}

/// `sources add <path> | remove <path> | list`
pub fn sources_cmd(args: &[String]) -> Result<(), String> {
    let usage = "usage: tidani-node-agent sources add <path> | remove <path> | list";
    let sub = args.first().map(String::as_str).ok_or(usage)?;
    let path = args.get(1);
    runtime()?.block_on(async {
        let running = Running::find().await;
        match (sub, path) {
            ("list", _) => {
                for p in AppConfig::load().aligner_sources {
                    println!("{p}");
                }
                Ok(())
            }
            ("add", Some(p)) => {
                let added = match &running {
                    Some(agent) => {
                        let (status, body) =
                            agent.call(reqwest::Method::POST, "/sources", Some(json!({ "path": absolute(p) }))).await?;
                        if status != 200 {
                            return Err(body["detail"].as_str().unwrap_or("refused").to_string());
                        }
                        body["path"].as_str().unwrap_or(p).to_string()
                    }
                    None => sources::add(p)?,
                };
                println!("Sharing {added}");
                Ok(())
            }
            ("remove", Some(p)) => {
                let removed = match &running {
                    Some(agent) => {
                        let (status, body) = agent
                            .call(reqwest::Method::DELETE, "/sources", Some(json!({ "path": absolute(p) })))
                            .await?;
                        if status != 204 {
                            return Err(body["detail"].as_str().unwrap_or("refused").to_string());
                        }
                        p.to_string()
                    }
                    None => sources::remove(p)?,
                };
                println!("No longer sharing {removed}");
                Ok(())
            }
            _ => Err(usage.to_string()),
        }
    })
}

/// The running agent resolves a relative path against its own directory, not ours.
fn absolute(path: &str) -> String {
    std::path::absolute(Path::new(path)).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string())
}

/// `status`: from the running agent, or from the saved settings.
pub fn status() -> Result<(), String> {
    runtime()?.block_on(async {
        let config = AppConfig::load();
        let live = match Running::find().await {
            Some(agent) => agent.call(reqwest::Method::GET, "/status", None).await.ok().map(|(_, b)| b),
            None => None,
        };
        let (path, built) = match &live {
            Some(b) => {
                (b["aligner_path"].as_str().map(str::to_string), b["aligner_built"].as_str().map(str::to_string))
            }
            None => process::aligner_info(),
        };
        let state = match &live {
            Some(b) => b["state"].as_str().unwrap_or("unknown").to_string(),
            None if device::registered(&config) => "agent not running".to_string(),
            None => "not set up (agent not running)".to_string(),
        };
        println!("state:      {state}");
        println!("name:       {}", config.node_name.as_deref().unwrap_or("-"));
        println!("server:     {}", config.server_url);
        println!("aligner:    {} (built {})", path.as_deref().unwrap_or("not found"), built.as_deref().unwrap_or("-"));
        println!("autostart:  {}", if login::enabled() { "on" } else { "off" });
        println!("keep sharing: {}   start with app: {}", config.keep_sharing, config.start_with_app);
        println!("sources:");
        if config.aligner_sources.is_empty() {
            println!("  (none)");
        }
        for s in &config.aligner_sources {
            println!("  {s}");
        }
        Ok(())
    })
}
