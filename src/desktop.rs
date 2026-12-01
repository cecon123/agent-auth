use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOutcome {
    Restarted(u32),
    NotRunning,
    TimedOut(u32),
}

pub trait DesktopControl {
    fn detect_pid(&self) -> Option<u32>;
    fn restart_if_running(&self) -> Result<RestartOutcome, String>;
}

pub struct PlatformDesktopControl {
    pub singleton_lock: PathBuf,
}

impl PlatformDesktopControl {
    pub fn new(singleton_lock: PathBuf) -> Self {
        Self { singleton_lock }
    }
}

pub fn parse_singleton_lock_pid(target: &str) -> Option<u32> {
    let (_, pid_str) = target.rsplit_once('-')?;
    pid_str.parse::<u32>().ok().filter(|&p| p > 0)
}

pub fn is_antigravity_main_cmdline(cmdline_nul: &[u8]) -> bool {
    let args: Vec<&str> = cmdline_nul
        .split(|&b| b == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .flat_map(|s| s.split_whitespace())
        .collect();
    let Some(exe) = args.first() else {
        return false;
    };
    let exe_name = std::path::Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if !exe_name.eq_ignore_ascii_case("antigravity") {
        return false;
    }
    !args
        .iter()
        .skip(1)
        .any(|a| a.starts_with("--type=") || a.starts_with("--import="))
}

pub fn parse_tasklist_pid(csv_output: &str) -> Option<u32> {
    for line in csv_output.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('"') {
            continue;
        }
        let mut parts = trimmed.split("\",\"");
        let name = parts.next()?.trim_start_matches('"');
        let pid_field = parts.next()?.trim_matches('"');
        if name.eq_ignore_ascii_case("Antigravity.exe") {
            if let Ok(pid) = pid_field.parse::<u32>() {
                if pid > 0 {
                    return Some(pid);
                }
            }
        }
    }
    None
}

pub fn parse_tasklist_window_pids(csv_output: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    for line in csv_output.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('"') {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .trim_start_matches('"')
            .trim_end_matches('"')
            .split("\",\"")
            .collect();
        if cols.len() < 9 {
            continue;
        }
        let name = cols[0];
        let pid_field = cols[1];
        let title = cols.last().copied().unwrap_or("").trim();
        if name.eq_ignore_ascii_case("Antigravity.exe")
            && !title.is_empty()
            && !title.eq_ignore_ascii_case("N/A")
        {
            if let Ok(pid) = pid_field.parse::<u32>() {
                if pid > 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
    }
    pids
}

#[cfg(target_os = "linux")]
impl DesktopControl for PlatformDesktopControl {
    fn detect_pid(&self) -> Option<u32> {
        if let Ok(target) = std::fs::read_link(&self.singleton_lock) {
            if let Some(target_str) = target.to_str() {
                if let Some(pid) = parse_singleton_lock_pid(target_str) {
                    if let Ok(cmd) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                        if is_antigravity_main_cmdline(&cmd) {
                            return Some(pid);
                        }
                    }
                }
            }
        }

        let entries = std::fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if let Ok(cmd) = std::fs::read(entry.path().join("cmdline")) {
                if is_antigravity_main_cmdline(&cmd) {
                    return Some(pid);
                }
            }
        }
        None
    }

    fn restart_if_running(&self) -> Result<RestartOutcome, String> {
        let Some(pid) = self.detect_pid() else {
            return Ok(RestartOutcome::NotRunning);
        };

        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("Failed to send SIGTERM to Antigravity Desktop (pid {pid}): {err}"));
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return Ok(RestartOutcome::TimedOut(pid));
        }

        let bin = find_linux_desktop_bin().ok_or_else(|| {
            "Antigravity Desktop exited, but could not find 'antigravity' binary to relaunch"
                .to_string()
        })?;

        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(&bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to relaunch Antigravity Desktop ({}): {e}", bin.display()))?;
        Ok(RestartOutcome::Restarted(child.id()))
    }
}

#[cfg(target_os = "linux")]
fn find_linux_desktop_bin() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("antigravity");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for fallback in ["/usr/local/bin/antigravity", "/opt/antigravity/antigravity"] {
        let p = PathBuf::from(fallback);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(windows)]
impl DesktopControl for PlatformDesktopControl {
    fn detect_pid(&self) -> Option<u32> {
        let out = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq Antigravity.exe", "/FO", "CSV", "/NH"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_tasklist_pid(&String::from_utf8_lossy(&out.stdout))
    }

    fn restart_if_running(&self) -> Result<RestartOutcome, String> {
        let Some(pid) = self.detect_pid() else {
            return Ok(RestartOutcome::NotRunning);
        };

        // Close only GUI window-owning Antigravity.exe PIDs so windowless Electron
        // subprocesses (GPU/renderer/utility) do not trigger false taskkill errors.
        let window_pids = Command::new("tasklist")
            .args([
                "/FI",
                "IMAGENAME eq Antigravity.exe",
                "/V",
                "/FO",
                "CSV",
                "/NH",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_tasklist_window_pids(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default();

        if !window_pids.is_empty() {
            for wp in window_pids {
                let _ = Command::new("taskkill")
                    .args(["/PID", &wp.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        } else {
            // Fallback: send WM_CLOSE across matching images; ignore non-zero caused by
            // windowless helper subprocesses and rely on the exit poll below.
            let _ = Command::new("taskkill")
                .args(["/IM", "Antigravity.exe"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.detect_pid().is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.detect_pid().is_some() {
            return Ok(RestartOutcome::TimedOut(pid));
        }

        let bin = find_windows_desktop_bin().ok_or_else(|| {
            "Antigravity Desktop exited, but could not find Antigravity.exe to relaunch".to_string()
        })?;

        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

        let child = Command::new(&bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("Failed to relaunch Antigravity Desktop ({}): {e}", bin.display()))?;
        Ok(RestartOutcome::Restarted(child.id()))
    }
}

#[cfg(windows)]
fn find_windows_desktop_bin() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["Antigravity.exe", "antigravity.exe"] {
                let cand = dir.join(name);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    let mut candidates = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&local).join("Programs").join("Antigravity").join("Antigravity.exe"));
        candidates.push(PathBuf::from(&local).join("Antigravity").join("Antigravity.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Antigravity").join("Antigravity.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_singleton_lock_pid() {
        assert_eq!(parse_singleton_lock_pid("fedora-20478"), Some(20478));
        assert_eq!(parse_singleton_lock_pid("my-work-host-999"), Some(999));
        assert_eq!(parse_singleton_lock_pid("invalid"), None);
        assert_eq!(parse_singleton_lock_pid("host-0"), None);
    }

    #[test]
    fn test_is_antigravity_main_cmdline() {
        assert!(is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity\0--remote-debugging-port=0\0"
        ));
        // Real Linux Electron rewrites argv into a single space-separated cmdline string
        assert!(is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity --remote-debugging-port=0\0"
        ));
        assert!(!is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity --type=zygote --no-zygote-sandbox\0"
        ));
        assert!(!is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity\0--type=zygote\0"
        ));
        assert!(!is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity\0--type=renderer\0"
        ));
        assert!(!is_antigravity_main_cmdline(
            b"/opt/antigravity/antigravity\0--import=file:///x/main.mjs\0"
        ));
        assert!(!is_antigravity_main_cmdline(b"/usr/local/bin/agy-auth\0status\0"));
        assert!(!is_antigravity_main_cmdline(b"/home/u/.local/bin/agy\0"));
    }

    #[test]
    fn test_parse_tasklist_pid() {
        let csv = "\"Antigravity.exe\",\"12480\",\"Console\",\"1\",\"185,432 K\"\r\n\"Antigravity.exe\",\"12500\",\"Console\",\"1\",\"42,000 K\"\r\n";
        assert_eq!(parse_tasklist_pid(csv), Some(12480));
        assert_eq!(
            parse_tasklist_pid("INFO: No tasks are running which match the specified criteria.\r\n"),
            None
        );
    }

    #[test]
    fn test_parse_tasklist_window_pids_ignores_windowless_subprocesses() {
        let csv = concat!(
            "\"Antigravity.exe\",\"12480\",\"Console\",\"1\",\"185,432 K\",\"Running\",\"HOST\\user\",\"0:01:12\",\"Antigravity\"\r\n",
            "\"Antigravity.exe\",\"12500\",\"Console\",\"1\",\"42,000 K\",\"Running\",\"HOST\\user\",\"0:00:05\",\"N/A\"\r\n",
            "\"Antigravity.exe\",\"12510\",\"Console\",\"1\",\"90,000 K\",\"Running\",\"HOST\\user\",\"0:00:10\",\"\"\r\n",
        );
        assert_eq!(parse_tasklist_window_pids(csv), vec![12480]);
    }
}
