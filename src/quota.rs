use crate::store::{QuotaBucket, QuotaSnapshot};
use chrono::{DateTime, Utc};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    pub email: Option<String>,
    pub plan_tier: Option<String>,
    pub quota: QuotaSnapshot,
}

pub trait QuotaProber {
    fn probe_active(&self) -> Result<ProbeResult, String>;
}

pub struct AgyPtyProber {
    pub timeout: Duration,
}

impl Default for AgyPtyProber {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Deserialize)]
struct RawStatusLine {
    email: Option<String>,
    plan_tier: Option<String>,
    quota: Option<BTreeMap<String, RawQuotaBucket>>,
}

#[derive(Deserialize)]
struct RawQuotaBucket {
    remaining_fraction: Option<f64>,
    remaining_amount: Option<f64>,
    reset_time: Option<String>,
    reset_in_seconds: Option<i64>,
    #[serde(default)]
    disabled: bool,
}

pub fn parse_statusline_payload(
    raw: &str,
    now: DateTime<Utc>,
) -> Result<Option<ProbeResult>, String> {
    let parsed: RawStatusLine = serde_json::from_str(raw)
        .map_err(|e| format!("Invalid statusLine JSON payload: {e}"))?;
    let Some(raw_quota) = parsed.quota else {
        return Ok(None);
    };
    if raw_quota.is_empty() {
        return Ok(None);
    }

    let mut buckets = BTreeMap::new();
    for (k, v) in raw_quota {
        let reset_time = v
            .reset_time
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc));
        buckets.insert(
            k,
            QuotaBucket {
                remaining_fraction: v.remaining_fraction,
                remaining_amount: v.remaining_amount,
                reset_time,
                reset_in_seconds: v.reset_in_seconds,
                disabled: v.disabled,
            },
        );
    }

    Ok(Some(ProbeResult {
        email: parsed.email.filter(|s| !s.trim().is_empty()),
        plan_tier: parsed.plan_tier.filter(|s| !s.trim().is_empty()),
        quota: QuotaSnapshot {
            fetched_at: now,
            buckets,
            reset_credits: None,
        },
    }))
}

pub fn write_capture_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".capture.{}.{nanos}.part", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("Failed to create capture temp file: {e}"))?;
    if let Err(e) = f.write_all(bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to write capture temp file: {e}"));
    }
    drop(f);

    #[cfg(windows)]
    {
        let mut last_err = None;
        for attempt in 0..5 {
            match fs::rename(&tmp, dest) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!("Failed to move capture file: {e}"));
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(format!("Failed to move capture file: {}", last_err.unwrap()));
    }

    #[cfg(not(windows))]
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to move capture file: {e}")
    })
}

struct TempProbeDir(PathBuf);

impl Drop for TempProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildKillGuard(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.0.process_id() {
            // Terminate the entire PTY session/process group so grandchildren cannot leak
            unsafe {
                let _ = libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn format_capture_command(exe_str: &str, out_str: &str, is_windows: bool) -> String {
    if is_windows {
        // Prefixing `call ` prevents cmd.exe /C from stripping leading/trailing quotes
        // when the command line contains multiple quoted arguments.
        format!("call \"{exe_str}\" _capture \"{out_str}\"")
    } else {
        let sq = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        format!("{} _capture {}", sq(exe_str), sq(out_str))
    }
}

fn build_capture_command(out_path: &Path) -> Result<String, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed to locate agy-auth executable: {e}"))?;
    Ok(format_capture_command(
        &exe.to_string_lossy(),
        &out_path.to_string_lossy(),
        cfg!(windows),
    ))
}

fn build_agy_probe_command(settings: &str) -> CommandBuilder {
    #[cfg(windows)]
    {
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let exe = dir.join("agy.exe");
                if exe.is_file() {
                    let mut cmd = CommandBuilder::new(exe);
                    cmd.arg("--settings");
                    cmd.arg(settings);
                    return cmd;
                }
            }
            for dir in std::env::split_paths(&path_var) {
                for ext in ["agy.cmd", "agy.bat"] {
                    if dir.join(ext).is_file() {
                        let mut cmd = CommandBuilder::new("cmd.exe");
                        cmd.arg("/C");
                        cmd.arg("agy");
                        cmd.arg("--settings");
                        cmd.arg(settings);
                        return cmd;
                    }
                }
            }
        }
        let mut cmd = CommandBuilder::new("agy.exe");
        cmd.arg("--settings");
        cmd.arg(settings);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = CommandBuilder::new("agy");
        cmd.arg("--settings");
        cmd.arg(settings);
        cmd
    }
}

impl QuotaProber for AgyPtyProber {
    fn probe_active(&self) -> Result<ProbeResult, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir_path = std::env::temp_dir().join(format!("agy-auth-probe-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir_path)
            .map_err(|e| format!("Failed to create probe temp directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir_path, fs::Permissions::from_mode(0o700));
        }
        let _cleanup = TempProbeDir(dir_path.clone());
        let out_file = dir_path.join("status.json");

        let capture_cmd = build_capture_command(&out_file)?;
        let settings = serde_json::json!({
            "statusLine": {
                "type": "command",
                "enabled": true,
                "command": capture_cmd,
            }
        })
        .to_string();

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("Failed to allocate PTY for quota probe: {e}"))?;

        let cmd = build_agy_probe_command(&settings);

        let spawned = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("Failed to launch 'agy' for quota probe (is 'agy' in PATH?): {e}"))?;
        let mut child_guard = ChildKillGuard(spawned);
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("Failed to open PTY reader: {e}"))?;
        // Detached drain thread: avoids blocking indefinitely on join() if a grandchild
        // inherited the slave PTY fd; exits cleanly as soon as master/slave close.
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        });

        let deadline = Instant::now() + self.timeout;
        let mut found: Option<ProbeResult> = None;
        let mut first_quota_at: Option<Instant> = None;

        while Instant::now() < deadline {
            if let Ok(raw) = fs::read_to_string(&out_file) {
                if let Ok(Some(res)) = parse_statusline_payload(&raw, Utc::now()) {
                    let has_tier = res.plan_tier.is_some();
                    found = Some(res);
                    if has_tier {
                        break;
                    }
                    let started = *first_quota_at.get_or_insert_with(Instant::now);
                    if started.elapsed() >= Duration::from_millis(600) {
                        break;
                    }
                }
            }
            if let Ok(Some(_)) = child_guard.0.try_wait() {
                if let Ok(raw) = fs::read_to_string(&out_file) {
                    if let Ok(Some(res)) = parse_statusline_payload(&raw, Utc::now()) {
                        found = Some(res);
                    }
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        drop(child_guard);
        drop(pair.master);

        found.ok_or_else(|| {
            "Timed out waiting for Antigravity quota from 'agy' (session may be unauthenticated or offline)".to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_parse_statusline_payload_with_buckets() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T21:05:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let raw = r#"{
            "email": "alice@gmail.com",
            "plan_tier": "Google AI Pro",
            "quota": {
                "gemini-5h": {
                    "remaining_fraction": 0.90593296,
                    "reset_time": "2026-12-01T16:43:37Z",
                    "reset_in_seconds": 9495
                },
                "gemini-weekly": {
                    "remaining_fraction": 0.8786681,
                    "reset_time": "2026-12-08T06:43:37Z",
                    "reset_in_seconds": 578295
                },
                "3p-5h": {
                    "remaining_fraction": 1,
                    "reset_time": "1970-01-01T00:00:00Z",
                    "reset_in_seconds": 0
                },
                "custom-daily": {
                    "remaining_amount": 42,
                    "disabled": true
                }
            }
        }"#;

        let res = parse_statusline_payload(raw, now).unwrap().unwrap();
        assert_eq!(res.email.as_deref(), Some("alice@gmail.com"));
        assert_eq!(res.plan_tier.as_deref(), Some("Google AI Pro"));
        assert_eq!(res.quota.fetched_at, now);
        assert_eq!(res.quota.buckets.len(), 4);
        assert_eq!(
            res.quota.buckets["gemini-5h"].remaining_fraction,
            Some(0.90593296)
        );
        assert_eq!(
            res.quota.buckets["custom-daily"].remaining_amount,
            Some(42.0)
        );
        assert!(res.quota.buckets["custom-daily"].disabled);
    }

    #[test]
    fn test_parse_statusline_payload_empty_quota_returns_none() {
        let now = Utc::now();
        assert_eq!(
            parse_statusline_payload(r#"{"email": "a@b.com", "quota": {}}"#, now).unwrap(),
            None
        );
        assert_eq!(
            parse_statusline_payload(r#"{"email": "a@b.com"}"#, now).unwrap(),
            None
        );
    }

    #[test]
    fn test_write_capture_atomic() {
        let tmp = TempDir::new().unwrap();
        let dest = tmp.path().join("probe.json");
        write_capture_atomic(&dest, br#"{"ok":true}"#).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), r#"{"ok":true}"#);
        write_capture_atomic(&dest, br#"{"ok":2}"#).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), r#"{"ok":2}"#);
    }

    #[test]
    fn test_format_capture_command_windows_cmd_safe_and_unix_quoted() {
        let win = format_capture_command(
            r"C:\Users\My User\bin\agy-auth.exe",
            r"C:\Users\My User\AppData\Local\Temp\out.json",
            true,
        );
        // Must NOT start with '"' so cmd.exe /C never strips outer quotes!
        assert!(!win.starts_with('"'));
        assert!(win.starts_with("call "));
        assert!(win.contains(r#""C:\Users\My User\bin\agy-auth.exe""#));
        assert!(win.contains(r#""C:\Users\My User\AppData\Local\Temp\out.json""#));

        let unix = format_capture_command("/tmp/my bin/agy-auth", "/tmp/a'b/out.json", false);
        assert_eq!(unix, "'/tmp/my bin/agy-auth' _capture '/tmp/a'\\''b/out.json'");
    }
}
