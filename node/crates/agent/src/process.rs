// Finding the aligner, starting it the way the Tauri app did, and stopping it with everything
// it started. The aligner never outlives the agent: on Linux the kernel ends it when the agent
// dies, on Windows a job object does.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::process::{Child, Command};

use crate::paths;

/// Smaller than this is a placeholder from a dev checkout, not a build.
const MIN_REAL_BINARY_BYTES: u64 = 1_048_576;

fn is_real_binary(path: &Path) -> bool {
    // A Windows onedir build is a small launcher beside its `_internal/` payload.
    if path.parent().is_some_and(|p| p.join("_internal").is_dir()) {
        return true;
    }
    std::fs::metadata(path).is_ok_and(|m| m.len() >= MIN_REAL_BINARY_BYTES)
}

/// The aligner to run: the newer real build of the installed one and the one beside this agent. Never silently an older one: an old installed
/// binary once ran for weeks beside a newer build.
pub fn aligner_binary() -> Option<(PathBuf, SystemTime)> {
    let name = if cfg!(windows) { "aligner.exe" } else { "aligner" };
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.join(name)));
    let candidates: Vec<PathBuf> = [Some(paths::installed_aligner_bin()), beside].into_iter().flatten().collect();
    newest(&candidates)
}

/// The most recently modified real binary of `candidates`; the earlier one on a tie.
pub fn newest(candidates: &[PathBuf]) -> Option<(PathBuf, SystemTime)> {
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for path in candidates {
        if !path.exists() || !is_real_binary(path) {
            continue;
        }
        let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else { continue };
        if best.as_ref().is_none_or(|(_, at)| modified > *at) {
            best = Some((path.clone(), modified));
        }
    }
    best
}

/// `t` as RFC 3339 in UTC, to the second.
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// The chosen aligner's path and build time, as the status shows them.
pub fn aligner_info() -> (Option<String>, Option<String>) {
    match aligner_binary() {
        Some((path, at)) => (Some(path.to_string_lossy().into_owned()), Some(rfc3339(at))),
        None => (None, None),
    }
}

/// What the aligner is told about this node (environment variables it reads at start).
pub struct NodeEnv {
    pub server_url: String,
    pub node_name: String,
    pub node_id: String,
    pub org_id: String,
    pub grant_issuer: String,
    pub device_key: String,
}

/// Whether the aligner at `bin` takes its secrets on stdin (`aligner secrets-protocol` prints
/// [`secrets::handoff::PROTOCOL`]). The Rust node does; the Python aligner does not, and is
/// started the old way, with the device key in its environment. Answered once per binary
/// (path and modified time); a binary that does not answer within 5 s is the old kind.
pub fn speaks_secrets_pipe(bin: &Path) -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(PathBuf, SystemTime, bool)>> = Mutex::new(None);
    let modified = std::fs::metadata(bin).and_then(|m| m.modified()).ok();
    if let (Some(m), Ok(seen)) = (modified, SEEN.lock()) {
        if let Some((p, t, yes)) = seen.as_ref() {
            if p == bin && *t == m {
                return *yes;
            }
        }
    }
    let yes = ask_protocol(bin);
    if let (Some(m), Ok(mut seen)) = (modified, SEEN.lock()) {
        *seen = Some((bin.to_path_buf(), m, yes));
    }
    yes
}

fn ask_protocol(bin: &Path) -> bool {
    use std::io::Read;
    let Ok(mut child) = std::process::Command::new(bin)
        .arg("secrets-protocol")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                return status.success() && out.trim() == secrets::handoff::PROTOCOL;
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Start the aligner on 127.0.0.1:`port`, serving the paths in `sources_file`.
///
/// The Rust node gets its secrets (the at-rest storage key, the device key) on stdin, never
/// in its environment or arguments ([`secrets::handoff`]); the storage key comes from the OS
/// keystore, or a 0600 file when headless was asked for ([`secrets::keystore`]), and is made
/// on first use. If there is no keystore and headless was not asked for, the aligner is not
/// started and the message says how to choose the file.
pub fn spawn_aligner(port: u16, sources_file: &Path, env: &NodeEnv) -> Result<Child, String> {
    let port = port.to_string();
    let sources = sources_file.to_string_lossy().to_string();
    let serve = ["serve", "--sources-file", &sources, "--host", "127.0.0.1", "--port", &port];
    let mut handoff: Option<secrets::handoff::Handoff> = None;
    let mut cmd = if let Some((bin, built)) = aligner_binary() {
        eprintln!("node-agent: using the aligner at {} (built {})", bin.display(), rfc3339(built));
        let pipe = speaks_secrets_pipe(&bin);
        let mut cmd = Command::new(bin);
        cmd.args(serve);
        if pipe {
            let selection = secrets::keystore::select();
            let storage = secrets::keystore::storage_key(&selection).map_err(|e| e.to_string())?;
            if matches!(selection.location, secrets::keystore::Location::File { .. }) {
                eprintln!(
                    "node-agent: the storage key is kept in a file (headless); see the aligner README, \"At rest\""
                );
            }
            let device_key = (!env.device_key.is_empty()).then(|| zeroize::Zeroizing::new(env.device_key.clone()));
            handoff = Some(secrets::handoff::Handoff { storage, device_key });
            cmd.arg("--secrets-stdin");
        }
        cmd
    } else {
        return Err("The aligner isn't installed. Run the TiDani installer again.".to_string());
    };
    // The aligner logs at INFO by default, but a DEBUG one fills its 10 MB log with file events
    // in minutes: say INFO unless the person chose a level.
    if std::env::var_os("ALIGNER_LOG_LEVEL").is_none_or(|v| v.is_empty()) {
        cmd.env("ALIGNER_LOG_LEVEL", "INFO");
    }
    cmd.env("SWARM_SERVER_URL", &env.server_url)
        .env("SWARM_NODE_NAME", &env.node_name)
        .env("SWARM_NODE_ID", &env.node_id)
        .env("SWARM_ORG_ID", &env.org_id)
        .env("SWARM_GRANT_ISSUER", &env.grant_issuer)
        .env_remove("SWARM_DEVICE_KEY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if handoff.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        // The Python aligner reads the device key from its environment (legacy; it has no
        // at-rest encryption either).
        cmd.env("SWARM_DEVICE_KEY", &env.device_key).stdin(Stdio::null());
    }
    platform::prepare(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("Could not start the aligner: {e}"))?;
    platform::adopt(&child);
    if let (Some(h), Some(mut stdin)) = (handoff, child.stdin.take()) {
        // One short line: the pipe's buffer holds it, so this never waits on the aligner.
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let line = h.line();
            let _ = stdin.write_all(line.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    Ok(child)
}

/// Ask the aligner to stop, then make sure it has, with everything it started.
pub async fn stop(child: &mut Child) {
    platform::terminate(child);
    if tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await.is_err() {
        child.start_kill().ok();
        child.wait().await.ok();
    }
}

#[cfg(unix)]
mod platform {
    use tokio::process::{Child, Command};

    pub fn prepare(cmd: &mut Command) {
        #[cfg(target_os = "linux")]
        // SAFETY: prctl is async-signal-safe; this runs in the child between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        #[cfg(not(target_os = "linux"))]
        let _ = cmd;
    }

    pub fn adopt(_child: &Child) {}

    /// SIGTERM: uvicorn shuts down cleanly and the relay says goodbye.
    pub fn terminate(child: &Child) {
        if let Some(pid) = child.id() {
            // SAFETY: a plain kill(2) of our own child.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::sync::OnceLock;
    use tokio::process::{Child, Command};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// The aligner is a console program; without this, starting it opens a console window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub fn prepare(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    struct Job(HANDLE);
    // One kernel handle, never changed after it's made.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}
    static JOB: OnceLock<Option<Job>> = OnceLock::new();

    /// Everything in this job ends when the agent does, however it ends. The PyInstaller
    /// bootloader's own child joins the job with it.
    fn job() -> Option<HANDLE> {
        JOB.get_or_init(|| unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
            let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(Job(job))
        })
        .as_ref()
        .map(|j| j.0)
    }

    pub fn adopt(child: &Child) {
        let (Some(job), Some(handle)) = (job(), child.raw_handle()) else { return };
        if let Err(e) = unsafe { AssignProcessToJobObject(job, HANDLE(handle)) } {
            eprintln!("node-agent: the aligner runs outside the agent's job: {e}");
        }
    }

    /// The bootloader's child would survive killing the bootloader alone: end the whole tree.
    pub fn terminate(child: &Child) {
        if let Some(pid) = child.id() {
            let mut cmd = std::process::Command::new("taskkill");
            std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
            cmd.args(["/PID", &pid.to_string(), "/T", "/F"]).output().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn binary(dir: &Path, name: &str, age_secs: u64) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, vec![0u8; MIN_REAL_BINARY_BYTES as usize]).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age_secs)).unwrap();
        path
    }

    #[test]
    fn the_newest_real_binary_wins_not_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let old = binary(dir.path(), "old", 1_000_000);
        let new = binary(dir.path(), "new", 10);
        let placeholder = dir.path().join("placeholder");
        std::fs::write(&placeholder, "tiny").unwrap();
        let missing = dir.path().join("missing");

        let (path, _) = newest(&[old.clone(), missing.clone(), new.clone()]).unwrap();
        assert_eq!(path, new);
        // A newer placeholder is not a build.
        let (path, _) = newest(&[old.clone(), placeholder]).unwrap();
        assert_eq!(path, old);
        assert!(newest(&[missing]).is_none());
        assert!(newest(&[]).is_none());
    }

    #[test]
    fn a_tie_keeps_the_earlier_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let a = binary(dir.path(), "a", 50);
        let b = dir.path().join("b");
        std::fs::copy(&a, &b).unwrap();
        let at = std::fs::metadata(&a).unwrap().modified().unwrap();
        std::fs::OpenOptions::new().write(true).open(&b).unwrap().set_modified(at).unwrap();
        assert_eq!(newest(&[a.clone(), b]).unwrap().0, a);
    }

    #[test]
    fn times_print_as_rfc3339_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(UNIX_EPOCH + Duration::from_secs(1_783_000_000)), "2026-07-02T13:46:40Z");
        assert_eq!(rfc3339(UNIX_EPOCH + Duration::from_secs(951_782_400 + 86_399)), "2000-02-29T23:59:59Z");
    }
}
