// Starting the agent when this user logs in: a systemd user unit on Linux, a LaunchAgent on
// macOS, the Run key on Windows. The agent is a single instance, so one started by the app
// beside one started at login is harmless: the second exits.

use std::path::PathBuf;
#[cfg(not(target_os = "macos"))]
use std::process::Command;

/// The agent to start: the installed one (`~/.swarm/bin`, where the app puts it), not whatever
/// copy is running now, which may be a build in a temporary folder.
fn exe() -> Result<PathBuf, String> {
    let installed = crate::paths::swarm_dir().join("bin").join(if cfg!(windows) {
        "tidani-node-agent.exe"
    } else {
        "tidani-node-agent"
    });
    if installed.is_file() {
        return Ok(installed);
    }
    std::env::current_exe().map_err(|e| format!("Where is this program? {e}"))
}

/// A systemd system unit for a server with no one logging in: runs as `user`, from boot.
pub fn system_unit(exe: &std::path::Path, user: &str) -> String {
    format!(
        "[Unit]\nDescription=TiDani node agent: shares this computer's folders with its workspace\n\
         After=network-online.target\nWants=network-online.target\n\n\
         [Service]\nUser={user}\nEnvironment=TIDANI_HEADLESS=1\nExecStart=\"{}\" serve\nRestart=on-failure\nRestartSec=10\n\n\
         [Install]\nWantedBy=multi-user.target\n",
        exe.display()
    )
}

/// Where `install --system` writes.
pub const SYSTEM_UNIT_PATH: &str = "/etc/systemd/system/tidani-node-agent.service";

/// `install --system`: write the unit if allowed, and say how to turn it on. Never runs sudo.
pub fn install_system() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("install --system is not supported yet on this system (Linux only)".to_string());
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| {
            std::process::Command::new("id")
                .arg("-un")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .filter(|u| !u.is_empty())
        .ok_or("Who is this user? Set USER.")?;
    let unit = system_unit(&exe()?, &user);
    let enable = "  sudo systemctl daemon-reload\n  sudo systemctl enable --now tidani-node-agent";
    match std::fs::write(SYSTEM_UNIT_PATH, &unit) {
        Ok(()) => println!("Wrote {SYSTEM_UNIT_PATH}. Turn it on with:\n{enable}"),
        Err(e) => {
            println!("Could not write {SYSTEM_UNIT_PATH} ({e}). Save this as that file (as root):\n\n{unit}\nthen run:\n{enable}");
        }
    }
    println!(
        "\nThe unit runs as {user} from boot, before anyone logs in. The alternative is the user unit \
         (`tidani-node-agent install`) plus `sudo loginctl enable-linger {user}`, which starts it at boot too."
    );
    Ok(())
}

/// macOS needs none: its LaunchAgent is only a file.
#[cfg(not(target_os = "macos"))]
fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;

    const UNIT: &str = "tidani-node-agent.service";

    fn unit_path() -> Result<PathBuf, String> {
        Ok(dirs::config_dir().ok_or("No config directory")?.join("systemd").join("user").join(UNIT))
    }

    pub fn install() -> Result<(), String> {
        let path = unit_path()?;
        std::fs::create_dir_all(path.parent().ok_or("No unit directory")?).map_err(|e| e.to_string())?;
        // systemd splits ExecStart on spaces unless quoted.
        let unit = format!(
            "[Unit]\nDescription=TiDani node agent: shares this computer's folders with its workspace\n\n\
             [Service]\nExecStart=\"{}\" serve\nRestart=on-failure\nRestartSec=10\n\n\
             [Install]\nWantedBy=default.target\n",
            exe()?.display()
        );
        std::fs::write(&path, unit).map_err(|e| e.to_string())?;
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
        run(Command::new("systemctl").args(["--user", "enable", UNIT]))
    }

    pub fn enabled() -> bool {
        unit_path().is_ok_and(|p| p.exists())
    }

    pub fn uninstall() -> Result<(), String> {
        run(Command::new("systemctl").args(["--user", "disable", UNIT])).ok();
        let path = unit_path()?;
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    const LABEL: &str = "tech.tidani.node-agent";

    fn plist_path() -> Result<PathBuf, String> {
        Ok(dirs::home_dir()
            .ok_or("No home directory")?
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LABEL}.plist")))
    }

    fn escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }

    pub fn install() -> Result<(), String> {
        let path = plist_path()?;
        std::fs::create_dir_all(path.parent().ok_or("No LaunchAgents directory")?).map_err(|e| e.to_string())?;
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>\
             <key>Label</key><string>{LABEL}</string>\
             <key>ProgramArguments</key><array><string>{}</string><string>serve</string></array>\
             <key>RunAtLoad</key><true/>\
             </dict></plist>\n",
            escape(&exe()?.to_string_lossy())
        );
        std::fs::write(&path, plist).map_err(|e| e.to_string())
    }

    pub fn enabled() -> bool {
        plist_path().is_ok_and(|p| p.exists())
    }

    pub fn uninstall() -> Result<(), String> {
        let path = plist_path()?;
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::process::CommandExt;

    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "TiDaniNodeAgent";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn reg(args: &[&str]) -> Result<(), String> {
        run(Command::new("reg").args(args).creation_flags(CREATE_NO_WINDOW))
    }

    pub fn install() -> Result<(), String> {
        let command = format!("\"{}\" serve", exe()?.display());
        reg(&["add", RUN_KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &command, "/f"])
    }

    pub fn enabled() -> bool {
        reg(&["query", RUN_KEY, "/v", VALUE]).is_ok()
    }

    pub fn uninstall() -> Result<(), String> {
        reg(&["delete", RUN_KEY, "/v", VALUE, "/f"]).ok();
        Ok(())
    }
}

pub use os::{enabled, install, uninstall};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_unit_runs_as_the_user_from_boot() {
        let unit = system_unit(std::path::Path::new("/home/a b/.swarm/bin/tidani-node-agent"), "alice");
        assert!(unit.contains("User=alice"));
        assert!(unit.contains("ExecStart=\"/home/a b/.swarm/bin/tidani-node-agent\" serve"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=multi-user.target"));
    }
}
