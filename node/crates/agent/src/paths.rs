use std::path::PathBuf;

/// `~/.swarm`, where the app, the aligner and this agent keep their files. `SWARM_AGENT_HOME`
/// moves it (tests, and a second agent beside a real one).
pub fn swarm_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SWARM_AGENT_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::home_dir().expect("home directory must be resolvable").join(".swarm")
}

/// What the agent writes for the app: its address and token (`agent.json`), and its lock.
pub fn agent_dir() -> PathBuf {
    swarm_dir().join("agent")
}

pub fn logs_dir() -> PathBuf {
    swarm_dir().join("logs")
}

/// Where an installed aligner lives.
pub fn installed_aligner_bin() -> PathBuf {
    swarm_dir().join("bin").join(if cfg!(windows) { "aligner.exe" } else { "aligner" })
}

/// The aligner's local admin token, which it writes at startup.
pub fn admin_token() -> PathBuf {
    swarm_dir().join("aligner").join(".admin_token")
}
