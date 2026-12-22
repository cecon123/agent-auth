use crate::store::{QuotaBucket, QuotaSnapshot};
use chrono::{DateTime, Utc};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    pub email: Option<String>,
    pub plan_tier: Option<String>,
    pub quota: QuotaSnapshot,
    pub refreshed_credential_raw: Option<String>,
}

pub trait QuotaProber: Sync {
    fn probe_active(&self) -> Result<ProbeResult, String>;

    fn probe_credential(
        &self,
        _credential_raw: &str,
        _need_tier: bool,
    ) -> Result<ProbeResult, String> {
        self.probe_active()
    }

    fn supports_isolated_parallel(&self) -> bool {
        false
    }
}

pub struct AgyPtyProber {
    pub timeout: Duration,
}

impl Default for AgyPtyProber {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(18),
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

#[derive(Deserialize)]
struct RawUsageOutput {
    status: Option<String>,
    error: Option<String>,
    command: Option<RawUsageCommand>,
}

#[derive(Deserialize)]
struct RawUsageCommand {
    data: Option<RawUsageData>,
}

#[derive(Deserialize)]
struct RawUsageData {
    #[serde(default)]
    groups: Vec<RawUsageGroup>,
}

#[derive(Deserialize)]
struct RawUsageGroup {
    name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    buckets: Vec<RawUsageBucket>,
}

#[derive(Deserialize)]
struct RawUsageBucket {
    id: Option<String>,
    window: Option<String>,
    name: Option<String>,
    remaining_fraction: Option<f64>,
    remaining_amount: Option<f64>,
    reset_time: Option<String>,
    reset_in_seconds: Option<i64>,
    #[serde(default)]
    disabled: bool,
}

pub fn extract_group_models(description: Option<&str>) -> Vec<String> {
    let Some(raw) = description.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    const PREFIX: &str = "models within this group:";
    let body = if raw
        .get(..PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
    {
        raw[PREFIX.len()..].trim()
    } else {
        return Vec::new();
    };
    body.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn parse_usage_json_payload(raw: &str, now: DateTime<Utc>) -> Result<QuotaSnapshot, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty response from 'agy -p /usage'".into());
    }
    if trimmed.contains("Authentication required.") {
        return Err("Antigravity token expired or unauthorized — sign in again with 'agy-auth login'".into());
    }

    // `agy -p /usage --output-format json` may emit non-JSON startup noise before the final JSON line
    let parsed: RawUsageOutput = serde_json::from_str::<RawUsageOutput>(trimmed)
        .ok()
        .filter(|p| p.status.is_some())
        .or_else(|| {
            trimmed
                .lines()
                .rev()
                .map(str::trim)
                .filter(|l| l.starts_with('{') && l.ends_with('}'))
                .find_map(|l| {
                    serde_json::from_str::<RawUsageOutput>(l)
                        .ok()
                        .filter(|p| p.status.is_some())
                })
        })
        .ok_or_else(|| "Failed to parse JSON output from 'agy -p /usage'".to_string())?;

    if parsed.status.as_deref() != Some("SUCCESS") {
        let msg = parsed
            .error
            .or(parsed.status)
            .unwrap_or_else(|| "unknown error".into());
        return Err(format!("Antigravity /usage returned {msg}"));
    }

    let groups = parsed
        .command
        .and_then(|c| c.data)
        .map(|d| d.groups)
        .unwrap_or_default();

    let mut buckets = BTreeMap::new();
    let mut group_models: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for group in groups {
        let gname_lower = group.name.as_deref().unwrap_or("").to_lowercase();
        let mut group_key: Option<&'static str> = None;

        for b in &group.buckets {
            let key = b
                .id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(b.window.as_deref().filter(|s| !s.trim().is_empty()))
                .or(b.name.as_deref().filter(|s| !s.trim().is_empty()))
                .unwrap_or("unknown")
                .to_owned();

            if key.starts_with("gemini-") {
                group_key = Some("gemini");
            } else if key.starts_with("3p-") {
                group_key = Some("3p");
            }

            let reset_time = b
                .reset_time
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let reset_in_seconds = b.reset_in_seconds.or_else(|| {
                reset_time.map(|rt| {
                    if rt.timestamp() <= 0 {
                        0
                    } else {
                        (rt - now).num_seconds().max(0)
                    }
                })
            });

            buckets.insert(
                key,
                QuotaBucket {
                    remaining_fraction: b.remaining_fraction,
                    remaining_amount: b.remaining_amount,
                    reset_time,
                    reset_in_seconds,
                    disabled: b.disabled,
                },
            );
        }

        let resolved_group_key = group_key.or_else(|| {
            if gname_lower.contains("gemini") {
                Some("gemini")
            } else if gname_lower.contains("claude")
                || gname_lower.contains("gpt")
                || gname_lower.contains("3p")
            {
                Some("3p")
            } else {
                None
            }
        });
        let models = extract_group_models(group.description.as_deref());
        if let (Some(gk), false) = (resolved_group_key, models.is_empty()) {
            group_models.insert(gk.to_owned(), models);
        }
    }

    if buckets.is_empty() {
        return Err("Antigravity /usage returned no quota buckets".into());
    }

    Ok(QuotaSnapshot {
        fetched_at: now,
        buckets,
        reset_credits: None,
        group_models,
    })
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
            group_models: BTreeMap::new(),
        },
        refreshed_credential_raw: None,
    }))
}

pub fn write_capture_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".capture.{}.{nanos}.{seq}.part", std::process::id()));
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
        Err(format!("Failed to move capture file: {}", last_err.unwrap()))
    }

    #[cfg(not(windows))]
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to move capture file: {e}")
    })
}

struct TempProbeDir(PathBuf);

impl TempProbeDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_path =
            std::env::temp_dir().join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&dir_path)
            .map_err(|e| format!("Failed to create probe temp directory: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir_path, fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir_path))
    }
}

impl Drop for TempProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    f.write_all(content)
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

struct ChildKillGuard(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(pid) = self.0.process_id() {
            unsafe {
                let _ = libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct StdChildGuard(std::process::Child);

impl Drop for StdChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn format_capture_command(exe_str: &str, out_str: &str, is_windows: bool) -> String {
    if is_windows {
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

fn new_agy_std_command(args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let exe = dir.join("agy.exe");
                if exe.is_file() {
                    let mut cmd = Command::new(exe);
                    cmd.args(args);
                    return cmd;
                }
            }
            for dir in std::env::split_paths(&path_var) {
                for ext in ["agy.cmd", "agy.bat"] {
                    if dir.join(ext).is_file() {
                        let mut cmd = Command::new("cmd.exe");
                        cmd.arg("/C").arg("agy").args(args);
                        return cmd;
                    }
                }
            }
        }
        let mut cmd = Command::new("agy.exe");
        cmd.args(args);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("agy");
        cmd.args(args);
        cmd
    }
}

fn apply_isolated_agy_env(cmd: &mut Command, tmp_home: &Path) {
    const STRIP_EXACT: &[&str] = &[
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_CLOUD_PROJECT",
        "GOOGLE_CLOUD_LOCATION",
        "GOOGLE_CLOUD_QUOTA_PROJECT",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "GCLOUD_PROJECT",
        "CLOUDSDK_CORE_PROJECT",
        "GEMINI_HOME",
        "BROWSER",
        "ELECTRON_RUN_AS_NODE",
        "CHROME_CRASHPAD_PIPE_NAME",
        "DBUS_SESSION_BUS_ADDRESS",
        "GNOME_KEYRING_CONTROL",
    ];

    cmd.env_clear();
    for (k, v) in std::env::vars_os() {
        let upper = k.to_string_lossy().to_uppercase();
        if STRIP_EXACT.contains(&upper.as_str())
            || upper.starts_with("ANTIGRAVITY_")
            || upper.starts_with("AGY_")
        {
            continue;
        }
        cmd.env(k, v);
    }

    cmd.env("HOME", tmp_home);
    cmd.env("XDG_CONFIG_HOME", tmp_home.join(".config"));
    #[cfg(target_os = "linux")]
    {
        cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent-agent-auth-bus");
    }
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", tmp_home);
        cmd.env("APPDATA", tmp_home.join("AppData").join("Roaming"));
        cmd.env("LOCALAPPDATA", tmp_home.join("AppData").join("Local"));
    }
    cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    // Forces `agy` (both >=1.6 CLI and legacy ACP) to read the isolated file token instead of
    // the shared OS keyring, allowing parallel multi-account probes with zero keyring swapping.
    cmd.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
    cmd.env("AGY_ACP_FORCE_FILE_STORAGE", "1");
    cmd.env("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0");
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut guard = StdChildGuard(
        cmd.spawn()
            .map_err(|e| format!("Failed to launch 'agy' (is 'agy' in PATH?): {e}"))?,
    );

    let stdout_pipe = guard.0.stdout.take();
    let stderr_pipe = guard.0.stderr.take();
    let (tx_out, rx_out) = std::sync::mpsc::channel::<String>();
    let (tx_err, rx_err) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_string(&mut s);
        }
        let _ = tx_out.send(s);
    });
    std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_string(&mut s);
        }
        let _ = tx_err.send(s);
    });

    let deadline = Instant::now() + timeout;
    let exit_code = loop {
        match guard.0.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    drop(guard);
                    return Err(format!(
                        "Timed out after {}s waiting for Antigravity quota from 'agy'",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("Failed waiting for 'agy': {e}")),
        }
    };

    // Bounded wait so a detached grandchild inheriting stdio pipes cannot stall after `agy` exits
    let stdout = rx_out
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or_default();
    let stderr = rx_err
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();
    Ok((exit_code, stdout, stderr))
}

pub fn parse_acp_tier_from_response(resp: &serde_json::Value) -> Option<String> {
    if let Some(name) = resp
        .pointer("/result/_meta/antigravity/tier/name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_owned());
    }
    let tier_id = resp
        .pointer("/result/_meta/antigravity/tier/id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mapped = match tier_id.to_ascii_lowercase().as_str() {
        "free-tier" | "starter-tier" => "Antigravity Starter Quota",
        "g1-pro-tier" | "pro-tier" => "Google AI Pro",
        "g1-ultra-tier" | "ultra-tier" => "Google AI Ultra",
        _ => tier_id,
    };
    Some(mapped.to_owned())
}

fn probe_acp_tier_isolated(
    credential_raw: &str,
    tmp_root: &Path,
    timeout: Duration,
) -> Option<String> {
    let acp_dir = tmp_root.join("acp");
    let app_dir = acp_dir.join("antigravity-acp");
    let token_path = app_dir.join("antigravity-oauth-token");
    write_private_file(&token_path, credential_raw.as_bytes()).ok()?;

    let acp_str = acp_dir.to_string_lossy().to_string();
    let mut cmd = new_agy_std_command(&[
        "acp",
        "--disable-telemetry",
        "--gemini-dir",
        &acp_str,
        "--app-data-dir",
        "antigravity-acp",
    ]);
    apply_isolated_agy_env(&mut cmd, tmp_root);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut guard = StdChildGuard(cmd.spawn().ok()?);
    let mut stdin = guard.0.stdin.take()?;
    let stdout = guard.0.stdout.take()?;

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + timeout.min(Duration::from_secs(10));
    let send = |stdin: &mut std::process::ChildStdin, msg: serde_json::Value| -> bool {
        writeln!(stdin, "{msg}").and_then(|_| stdin.flush()).is_ok()
    };
    let read_for_id = |target_id: u64, deadline: Instant| -> Option<serde_json::Value> {
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let line = rx.recv_timeout(rem).ok()?;
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if val.get("id").and_then(|v| v.as_u64()) == Some(target_id) {
                    return Some(val);
                }
            }
        }
    };

    if !send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": 1, "clientCapabilities": {} }
        }),
    ) {
        return None;
    }
    let init_resp = read_for_id(1, deadline)?;
    if init_resp.get("error").is_some() {
        return None;
    }

    if !send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "authenticate",
            "params": { "methodId": "oauth-personal" }
        }),
    ) {
        return None;
    }
    let auth_resp = read_for_id(2, deadline)?;
    parse_acp_tier_from_response(&auth_resp)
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
    fn supports_isolated_parallel(&self) -> bool {
        true
    }

    fn probe_credential(
        &self,
        credential_raw: &str,
        need_tier: bool,
    ) -> Result<ProbeResult, String> {
        let tmp = TempProbeDir::new("agent-auth-agy")?;
        let token_path = tmp
            .0
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        write_private_file(&token_path, credential_raw.as_bytes())?;

        let timeout = self.timeout;
        let tmp_path = &tmp.0;

        let (usage_res, tier_opt) = std::thread::scope(|s| {
            let h_usage = s.spawn(move || {
                // Prefer native `agy usage --json` (faster in agy >=1.6), falling back to
                // `agy -p /usage --output-format json` for older CLI versions.
                let mut cmd = new_agy_std_command(&["usage", "--json"]);
                apply_isolated_agy_env(&mut cmd, tmp_path);
                let (code, stdout, stderr) = run_command_with_timeout(cmd, timeout)?;
                let err_lower = stderr.to_ascii_lowercase();
                let need_legacy = stdout.trim().is_empty()
                    && (err_lower.contains("unknown")
                        || err_lower.contains("flag provided but not defined")
                        || err_lower.contains("usage of agy"));
                let (code, stdout, stderr) = if need_legacy {
                    let mut legacy_cmd =
                        new_agy_std_command(&["-p", "/usage", "--output-format", "json"]);
                    apply_isolated_agy_env(&mut legacy_cmd, tmp_path);
                    run_command_with_timeout(legacy_cmd, timeout)?
                } else {
                    (code, stdout, stderr)
                };
                if stdout.trim().is_empty() {
                    let msg = stderr
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map(str::trim)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("'agy' exited with code {code}"));
                    return Err(msg);
                }
                parse_usage_json_payload(&stdout, Utc::now())
            });
            let h_tier = need_tier
                .then(|| s.spawn(move || probe_acp_tier_isolated(credential_raw, tmp_path, timeout)));

            let usage = h_usage
                .join()
                .unwrap_or_else(|_| Err("Antigravity /usage worker panicked".into()));
            let tier = h_tier.and_then(|h| h.join().ok()).flatten();
            (usage, tier)
        });

        let quota = usage_res?;
        let unified_token_path = tmp
            .0
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token-unified");
        let refreshed_credential_raw = [unified_token_path, token_path]
            .into_iter()
            .find_map(|p| {
                fs::read_to_string(&p).ok().filter(|updated| {
                    updated != credential_raw
                        && serde_json::from_str::<serde_json::Value>(updated).is_ok()
                })
            });

        let email = refreshed_credential_raw
            .as_deref()
            .or(Some(credential_raw))
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|v| {
                v.get("id_token_email")
                    .and_then(|e| e.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });

        Ok(ProbeResult {
            email,
            plan_tier: tier_opt,
            quota,
            refreshed_credential_raw,
        })
    }

    fn probe_active(&self) -> Result<ProbeResult, String> {
        let tmp = TempProbeDir::new("agy-auth-probe")?;
        let out_file = tmp.0.join("status.json");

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
                    if started.elapsed() >= Duration::from_millis(350) {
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
            std::thread::sleep(Duration::from_millis(25));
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
    fn test_parse_usage_json_payload_extracts_buckets_and_models() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T16:35:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let raw = r#"
        {"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {
                "name":"Gemini Models",
                "description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Hydrogen",
                "buckets":[
                    {"id":"gemini-5h","window":"5h","remaining_fraction":0.7306,"reset_time":"2026-12-01T21:09:05Z"},
                    {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.9222,"reset_time":"2026-12-08T16:09:05Z"}
                ]
            },
            {
                "name":"Claude and GPT models",
                "description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5",
                "buckets":[
                    {"id":"3p-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}
                ]
            }
        ]}}}
        "#;

        let snap = parse_usage_json_payload(raw, now).unwrap();
        assert_eq!(snap.buckets.len(), 3);
        assert_eq!(snap.buckets["gemini-5h"].remaining_fraction, Some(0.7306));
        assert_eq!(snap.buckets["3p-5h"].reset_in_seconds, Some(0));
        assert_eq!(
            snap.group_models["gemini"],
            vec!["Gemini 4 Neon", "Gemini 4 Carbon", "Gemini 4 Hydrogen"]
        );
        assert_eq!(
            snap.group_models["3p"],
            vec!["Claude Opus 5.5", "Claude Sonnet 5.5"]
        );
    }

    #[test]
    fn test_parse_usage_json_payload_handles_auth_error() {
        let now = Utc::now();
        let err = parse_usage_json_payload("Authentication required.", now).unwrap_err();
        assert!(err.contains("expired") || err.contains("unauthorized"));
    }

    #[test]
    fn test_extract_group_models_safe_on_multibyte_utf8() {
        // Multi-byte UTF-8 characters spanning byte index 25 must never panic
        assert!(extract_group_models(Some("Các mô hình tiếng Việt rất dài ở đây")).is_empty());
        assert_eq!(
            extract_group_models(Some("Models within this group: Gemini 4 Neon")),
            vec!["Gemini 4 Neon"]
        );
    }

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
        assert!(!win.starts_with('"'));
        assert!(win.starts_with("call "));
        assert!(win.contains(r#""C:\Users\My User\bin\agy-auth.exe""#));
        assert!(win.contains(r#""C:\Users\My User\AppData\Local\Temp\out.json""#));

        let unix = format_capture_command("/tmp/my bin/agy-auth", "/tmp/a'b/out.json", false);
        assert_eq!(unix, "'/tmp/my bin/agy-auth' _capture '/tmp/a'\\''b/out.json'");
    }

    #[test]
    fn test_parse_acp_tier_from_response_prefers_name_and_maps_id_fallback() {
        let with_name = serde_json::json!({
            "result": { "_meta": { "antigravity": { "tier": {
                "name": "Antigravity Starter Quota",
                "id": "free-tier"
            }}}}
        });
        assert_eq!(
            parse_acp_tier_from_response(&with_name).as_deref(),
            Some("Antigravity Starter Quota")
        );

        let id_only = serde_json::json!({
            "result": { "_meta": { "antigravity": { "tier": {
                "id": "free-tier"
            }}}}
        });
        assert_eq!(
            parse_acp_tier_from_response(&id_only).as_deref(),
            Some("Antigravity Starter Quota")
        );

        let pro_id_only = serde_json::json!({
            "result": { "_meta": { "antigravity": { "tier": {
                "id": "g1-pro-tier"
            }}}}
        });
        assert_eq!(
            parse_acp_tier_from_response(&pro_id_only).as_deref(),
            Some("Google AI Pro")
        );
    }
}
