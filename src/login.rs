use crate::render::{RenderOptions, Spinner};
use dialoguer::console::measure_text_width;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static LOGIN_SEQ: AtomicU64 = AtomicU64::new(0);
static LOGIN_CANCELLED: AtomicBool = AtomicBool::new(false);

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GRAY: &str = "\x1b[90m";
const CYAN: &str = "\x1b[36m";
const BOLD_CYAN: &str = "\x1b[1;36m";
const BOLD_YELLOW: &str = "\x1b[1;33m";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessLoginResult {
    Completed {
        credential_raw: String,
        plan_tier: Option<String>,
    },
    Cancelled,
    FallbackInteractive,
    NoBrowser,
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create(parent: &Path, prefix: &str) -> Result<Self, String> {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create scratch parent {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = LOGIN_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create login scratch dir {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
extern "C" fn on_sigint(_: libc::c_int) {
    LOGIN_CANCELLED.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
unsafe extern "system" fn on_windows_ctrl_c(ctrl_type: u32) -> i32 {
    if ctrl_type == 0 || ctrl_type == 1 {
        LOGIN_CANCELLED.store(true, Ordering::SeqCst);
        1
    } else {
        0
    }
}

pub struct LoginCancelGuard {
    #[cfg(unix)]
    prev: libc::sighandler_t,
}

impl LoginCancelGuard {
    pub fn install() -> Self {
        LOGIN_CANCELLED.store(false, Ordering::SeqCst);
        #[cfg(unix)]
        {
            let prev = unsafe {
                libc::signal(
                    libc::SIGINT,
                    on_sigint as *const () as usize as libc::sighandler_t,
                )
            };
            Self { prev }
        }
        #[cfg(windows)]
        {
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                    Some(on_windows_ctrl_c),
                    1,
                );
            }
            Self {}
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self {}
        }
    }

    pub fn is_cancelled(&self) -> bool {
        LOGIN_CANCELLED.load(Ordering::SeqCst)
    }
}

impl Drop for LoginCancelGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::signal(libc::SIGINT, self.prev);
        }
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(on_windows_ctrl_c),
                0,
            );
        }
        LOGIN_CANCELLED.store(false, Ordering::SeqCst);
    }
}

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

pub fn extract_first_https_url(text: &str) -> Option<String> {
    let clean = strip_ansi(text);
    let idx = clean.find("https://")?;
    let rest = &clean[idx..];
    let url = rest
        .split_whitespace()
        .next()?
        .trim_end_matches(['.', ',', ')', ']', ';']);
    if url.len() > "https://".len() {
        Some(url.to_owned())
    } else {
        None
    }
}

pub fn extract_device_code(text: &str) -> Option<String> {
    let clean = strip_ansi(text);
    for token in clean.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        let Some((left, right)) = trimmed.split_once('-') else {
            continue;
        };
        if right.contains('-') {
            continue;
        }
        let valid_part = |p: &str| {
            (3..=6).contains(&p.len())
                && p.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        };
        if valid_part(left) && valid_part(right) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn paint(s: &str, code: &str, opts: RenderOptions) -> String {
    if opts.color {
        format!("{code}{s}{RESET}")
    } else {
        s.to_owned()
    }
}

fn print_login_panel(title: &str, lines: &[String], opts: RenderOptions) {
    let width = 84usize;
    let inner = width - 4;
    println!(
        "{} {} {}",
        paint("✦", BOLD_CYAN, opts),
        paint(title, BOLD, opts),
        paint("· agent-auth", DIM, opts)
    );
    println!("{}", paint(&format!("╭{}╮", "─".repeat(width - 2)), GRAY, opts));
    let border = paint("│", GRAY, opts);
    for line in lines {
        let w = measure_text_width(line);
        if w <= inner {
            let pad = inner - w;
            println!("{border} {line}{} {border}", " ".repeat(pad));
        } else {
            // Print long URLs unwrapped on their own plain line so terminals keep them clickable
            println!("{border} {line}");
        }
    }
    println!("{}", paint(&format!("╰{}╯", "─".repeat(width - 2)), GRAY, opts));
}

fn build_cli_command(program: &str, args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        if let Ok(path_var) = std::env::var("PATH") {
            let exe_name = format!("{program}.exe");
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(&exe_name);
                if candidate.is_file() {
                    let mut cmd = Command::new(candidate);
                    cmd.args(args);
                    return cmd;
                }
            }
            for dir in std::env::split_paths(&path_var) {
                for ext in ["cmd", "bat"] {
                    let candidate = dir.join(format!("{program}.{ext}"));
                    if candidate.is_file() {
                        let mut cmd = Command::new("cmd.exe");
                        cmd.arg("/C").arg(program).args(args);
                        return cmd;
                    }
                }
            }
        }
        let mut cmd = Command::new(format!("{program}.exe"));
        cmd.args(args);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }
}

pub fn run_codex_headless_login(
    scratch_parent: &Path,
    device_auth: bool,
    opts: RenderOptions,
) -> Result<HeadlessLoginResult, String> {
    let scratch = ScratchDir::create(scratch_parent, "codex-login")?;
    let args: &[&str] = if device_auth {
        &["login", "--device-auth"]
    } else {
        &["login"]
    };

    let mut cmd = build_cli_command("codex", args);
    cmd.env("CODEX_HOME", scratch.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut guard = ChildGuard(cmd.spawn().map_err(|e| {
        format!("Failed to launch 'codex' (is Codex CLI installed and on PATH?): {e}")
    })?);

    let (tx, rx) = mpsc::channel::<String>();
    if let Some(stdout) = guard.0.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let _ = tx_out.send(line);
            }
        });
    }
    if let Some(stderr) = guard.0.stderr.take() {
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                let _ = tx_err.send(line);
            }
        });
    }
    drop(tx);

    let cancel = LoginCancelGuard::install();
    let started = Instant::now();
    let mut auth_url: Option<String> = None;
    let mut device_code: Option<String> = None;
    let mut panel_shown = false;
    let mut spinner: Option<Spinner> = None;
    let mut last_lines: Vec<String> = Vec::new();

    loop {
        while let Ok(line) = rx.try_recv() {
            let clean = strip_ansi(&line).trim().to_owned();
            if !clean.is_empty() && !clean.starts_with("WARNING: proceeding") {
                last_lines.push(clean.clone());
                if last_lines.len() > 8 {
                    last_lines.remove(0);
                }
            }
            if auth_url.is_none() {
                auth_url = extract_first_https_url(&line);
            }
            if device_auth && device_code.is_none() {
                device_code = extract_device_code(&line);
            }
        }

        if !panel_shown {
            let ready = if device_auth {
                (auth_url.is_some() && device_code.is_some())
                    || started.elapsed() >= Duration::from_secs(4)
            } else {
                auth_url.is_some() || started.elapsed() >= Duration::from_millis(900)
            };
            if ready {
                panel_shown = true;
                if device_auth {
                    let url = auth_url
                        .as_deref()
                        .unwrap_or("https://auth.openai.com/codex/device");
                    let lines = if let Some(code) = device_code.as_deref() {
                        vec![
                            format!("  1. Open:  {}", paint(url, CYAN, opts)),
                            format!(
                                "  2. Code:  {}  {}",
                                paint(code, BOLD_YELLOW, opts),
                                paint("(expires in 15m)", GRAY, opts)
                            ),
                            format!(
                                "  {}",
                                paint(
                                    "Press Ctrl+C to cancel (your current session stays untouched).",
                                    DIM,
                                    opts
                                )
                            ),
                        ]
                    } else {
                        let mut fallback = vec![
                            format!("  Open:  {}", paint(url, CYAN, opts)),
                            format!(
                                "  {}",
                                paint(
                                    "Waiting for device code · Press Ctrl+C to cancel.",
                                    DIM,
                                    opts
                                )
                            ),
                        ];
                        if let Some(last) = last_lines.last() {
                            fallback.push(format!("  {}", paint(last, GRAY, opts)));
                        }
                        fallback
                    };
                    print_login_panel("Codex Device Login", &lines, opts);
                    spinner = Some(Spinner::start("Waiting for OpenAI device authorization..."));
                } else {
                    let lines = vec![
                        "  Browser opened for OpenAI sign-in. Complete login in your browser.".to_owned(),
                        format!(
                            "  {}",
                            paint(
                                "agent-auth will save automatically · Ctrl+C cancels safely.",
                                DIM,
                                opts
                            )
                        ),
                    ];
                    print_login_panel("Codex Login", &lines, opts);
                    if let Some(url) = &auth_url {
                        println!("  {} {}", paint("Fallback URL:", GRAY, opts), paint(url, DIM, opts));
                    }
                    spinner = Some(Spinner::start("Waiting for OpenAI sign-in..."));
                }
            }
        }

        if cancel.is_cancelled() {
            drop(spinner);
            drop(guard);
            return Ok(HeadlessLoginResult::Cancelled);
        }

        match guard.0.try_wait() {
            Ok(Some(status)) => {
                drop(spinner);
                if cancel.is_cancelled() {
                    return Ok(HeadlessLoginResult::Cancelled);
                }
                // Drain any remaining lines
                while let Ok(line) = rx.try_recv() {
                    let clean = strip_ansi(&line).trim().to_owned();
                    if !clean.is_empty() && !clean.starts_with("WARNING: proceeding") {
                        last_lines.push(clean);
                    }
                }
                if !status.success() {
                    let detail = last_lines
                        .last()
                        .cloned()
                        .unwrap_or_else(|| format!("codex login exited with status {status}"));
                    return Err(format!("Codex login failed: {detail}"));
                }
                let auth_path = scratch.path().join("auth.json");
                let raw = fs::read_to_string(&auth_path).map_err(|_| {
                    "Codex login completed but no auth.json was written.".to_string()
                })?;
                return Ok(HeadlessLoginResult::Completed {
                    credential_raw: raw,
                    plan_tier: None,
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                drop(spinner);
                return Err(format!("Failed waiting for 'codex login': {e}"));
            }
        }
    }
}

#[cfg(unix)]
fn install_unix_url_capture_shim(scratch: &Path) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt;
    let bin_dir = scratch.join("bin");
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("Failed to create login shim dir: {e}"))?;
    let _ = fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o700));

    // Append every URL opened by `agy acp` (e.g. agy >=1.5.30 opens a local /onboarding
    // page first and THEN opens https://accounts.google.com/o/oauth2/auth as a 2nd URL).
    let url_log = scratch.join("oauth-urls.log");
    let sq = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$1\" >> {}\n",
        sq(&url_log)
    );
    let shim_path = bin_dir.join("xdg-open");
    fs::write(&shim_path, script)
        .map_err(|e| format!("Failed to write URL capture shim: {e}"))?;
    fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Failed to chmod URL capture shim: {e}"))?;
    Ok((bin_dir, shim_path, url_log))
}

#[cfg(unix)]
fn open_url_in_real_user_browser(url: &str) {
    // Runs in `agent-auth`'s own pristine environment (real HOME, real XDG_CONFIG_HOME,
    // real DBUS_SESSION_BUS_ADDRESS) so the user's actual running default browser opens a new tab.
    let mut cmd = if let Some(browser) = std::env::var_os("BROWSER").filter(|v| !v.is_empty()) {
        Command::new(browser)
    } else {
        Command::new("xdg-open")
    };
    let _ = cmd
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn apply_isolated_agy_login_env(
    cmd: &mut Command,
    scratch: &Path,
    #[cfg(unix)] shim: Option<(&Path, &Path)>,
) {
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
        "ELECTRON_RUN_AS_NODE",
        "CHROME_CRASHPAD_PIPE_NAME",
        "GNOME_KEYRING_CONTROL",
    ];

    cmd.env_clear();
    let mut existing_path: Option<std::ffi::OsString> = None;
    for (k, v) in std::env::vars_os() {
        let upper = k.to_string_lossy().to_uppercase();
        if STRIP_EXACT.contains(&upper.as_str())
            || upper.starts_with("ANTIGRAVITY_")
            || upper.starts_with("AGY_")
        {
            continue;
        }
        if upper == "PATH" {
            existing_path = Some(v.clone());
        }
        cmd.env(k, v);
    }

    cmd.env("HOME", scratch);
    cmd.env("XDG_CONFIG_HOME", scratch.join(".config"));
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", scratch);
        cmd.env("APPDATA", scratch.join("AppData").join("Roaming"));
        cmd.env("LOCALAPPDATA", scratch.join("AppData").join("Local"));
    }
    #[cfg(target_os = "linux")]
    {
        // Prevent `agy acp` from reading or overwriting the user's live D-Bus Secret Service
        // keyring while `agent-auth` intercepts the OAuth URL and opens it in the real browser.
        cmd.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent-agent-auth-bus");
    }
    #[cfg(unix)]
    if let Some((bin_dir, shim_path)) = shim {
        let mut new_path = std::ffi::OsString::from(bin_dir.as_os_str());
        if let Some(orig) = existing_path {
            new_path.push(":");
            new_path.push(orig);
        }
        cmd.env("PATH", new_path);
        cmd.env("BROWSER", shim_path);
    }
    #[cfg(not(unix))]
    let _ = existing_path;
    cmd.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    cmd.env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1");
    cmd.env("AGY_ACP_FORCE_FILE_STORAGE", "1");
}

fn is_no_browser_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("no browser")
        || lower.contains("manual code entry")
        || lower.contains("remote ssh session")
        || lower.contains("remote (ssh)")
        || lower.contains("browser sign-in isn't available")
}

fn is_remote_headless_session() -> bool {
    let has_ssh = std::env::var_os("SSH_CONNECTION")
        .filter(|v| !v.is_empty())
        .is_some()
        || std::env::var_os("SSH_TTY")
            .filter(|v| !v.is_empty())
            .is_some();
    if has_ssh {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        let has_display = std::env::var_os("DISPLAY")
            .filter(|v| !v.is_empty())
            .is_some()
            || std::env::var_os("WAYLAND_DISPLAY")
                .filter(|v| !v.is_empty())
                .is_some();
        if !has_display {
            return true;
        }
    }
    false
}

pub fn find_isolated_agy_token_file(
    scratch: &Path,
    gemini_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = vec![
        scratch
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token-unified"),
        scratch
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
    ];
    if let Some(gdir) = gemini_dir {
        candidates.push(
            gdir.join("antigravity-acp")
                .join("antigravity-oauth-token-unified"),
        );
        candidates.push(gdir.join("antigravity-acp").join("antigravity-oauth-token"));
    }
    candidates.push(
        scratch
            .join(".gemini")
            .join("antigravity-acp")
            .join("antigravity-oauth-token-unified"),
    );
    candidates.push(
        scratch
            .join(".gemini")
            .join("antigravity-acp")
            .join("antigravity-oauth-token"),
    );
    candidates.into_iter().find(|p| p.is_file())
}

/// Primary Antigravity login path for `agy >= 1.6`: runs `agy login` directly in an isolated
/// scratch directory (opens Google OAuth immediately with zero onboarding SPA or ACP server boot).
/// Returns `Ok(None)` only when the installed `agy` CLI does not support the `login` subcommand.
fn run_agy_cli_login(
    scratch_parent: &Path,
    opts: RenderOptions,
) -> Result<Option<HeadlessLoginResult>, String> {
    let scratch = ScratchDir::create(scratch_parent, "agy-login")?;

    #[cfg(unix)]
    let (shim_bin_dir, shim_path, captured_url_file) =
        install_unix_url_capture_shim(scratch.path())?;

    let mut cmd = build_cli_command("agy", &["login"]);
    #[cfg(unix)]
    apply_isolated_agy_login_env(&mut cmd, scratch.path(), Some((&shim_bin_dir, &shim_path)));
    #[cfg(not(unix))]
    apply_isolated_agy_login_env(&mut cmd, scratch.path());
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut guard = ChildGuard(cmd.spawn().map_err(|e| {
        format!("Failed to launch 'agy' (is Antigravity CLI installed and on PATH?): {e}")
    })?);

    let (tx, rx) = mpsc::channel::<String>();
    if let Some(stdout) = guard.0.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let _ = tx_out.send(line);
            }
        });
    }
    if let Some(stderr) = guard.0.stderr.take() {
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                let _ = tx_err.send(line);
            }
        });
    }
    drop(tx);

    let cancel = LoginCancelGuard::install();
    let started = Instant::now();
    let mut panel_shown = false;
    let mut spinner: Option<Spinner> = None;
    let mut opened_urls: Vec<String> = Vec::new();
    let mut last_lines: Vec<String> = Vec::new();
    #[cfg(unix)]
    let mut seen_url_count = 0usize;

    loop {
        while let Ok(line) = rx.try_recv() {
            let clean = strip_ansi(&line).trim().to_owned();
            if !clean.is_empty() {
                if is_no_browser_message(&clean) {
                    drop(spinner);
                    drop(guard);
                    return Ok(Some(HeadlessLoginResult::NoBrowser));
                }
                last_lines.push(clean);
                if last_lines.len() > 10 {
                    last_lines.remove(0);
                }
            }
            if let Some(url) = extract_first_https_url(&line) {
                if !opened_urls.contains(&url) {
                    opened_urls.push(url.clone());
                    #[cfg(unix)]
                    open_url_in_real_user_browser(&url);
                    if panel_shown {
                        drop(spinner);
                        println!("  {} {}", paint("Browser URL:", GRAY, opts), paint(&url, DIM, opts));
                        spinner = Some(Spinner::start("Waiting for Google sign-in..."));
                    }
                }
            }
        }

        #[cfg(unix)]
        if let Ok(raw_log) = fs::read_to_string(&captured_url_file) {
            let new_urls: Vec<String> = raw_log
                .lines()
                .skip(seen_url_count)
                .map(|l| l.trim().to_owned())
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                .collect();
            if !new_urls.is_empty() {
                seen_url_count = raw_log.lines().count();
                for url in new_urls {
                    if !opened_urls.contains(&url) {
                        open_url_in_real_user_browser(&url);
                        opened_urls.push(url.clone());
                        if panel_shown {
                            drop(spinner);
                            println!(
                                "  {} {}",
                                paint("Browser URL:", GRAY, opts),
                                paint(&url, DIM, opts)
                            );
                            spinner = Some(Spinner::start("Waiting for Google sign-in..."));
                        }
                    }
                }
            }
        }

        if !panel_shown
            && (!opened_urls.is_empty() || started.elapsed() >= Duration::from_millis(1200))
        {
            panel_shown = true;
            let lines = vec![
                "  Browser opened for Google sign-in. Complete login in your browser.".to_owned(),
                format!(
                    "  {}",
                    paint(
                        "agent-auth will save automatically · Ctrl+C cancels safely.",
                        DIM,
                        opts
                    )
                ),
            ];
            print_login_panel("Antigravity Login", &lines, opts);
            if let Some(u) = opened_urls.last() {
                println!("  {} {}", paint("Fallback URL:", GRAY, opts), paint(u, DIM, opts));
            }
            spinner = Some(Spinner::start("Waiting for Google sign-in..."));
        }

        if cancel.is_cancelled() {
            drop(spinner);
            drop(guard);
            return Ok(Some(HeadlessLoginResult::Cancelled));
        }

        match guard.0.try_wait() {
            Ok(Some(status)) => {
                drop(spinner);
                if cancel.is_cancelled() {
                    return Ok(Some(HeadlessLoginResult::Cancelled));
                }
                while let Ok(line) = rx.try_recv() {
                    let clean = strip_ansi(&line).trim().to_owned();
                    if !clean.is_empty() {
                        last_lines.push(clean);
                    }
                }
                let combined = last_lines.join("\n");
                if is_no_browser_message(&combined) {
                    return Ok(Some(HeadlessLoginResult::NoBrowser));
                }
                if !status.success() {
                    // Older `agy` versions (< 1.6) don't have the `login` subcommand; let the
                    // caller fall back seamlessly to the ACP JSON-RPC login path.
                    if opened_urls.is_empty() && started.elapsed() < Duration::from_secs(5) {
                        return Ok(None);
                    }
                    let detail = last_lines
                        .last()
                        .cloned()
                        .unwrap_or_else(|| format!("agy login exited with status {status}"));
                    if detail.to_ascii_lowercase().contains("cancel") {
                        return Ok(Some(HeadlessLoginResult::Cancelled));
                    }
                    return Err(format!("Antigravity login failed: {detail}"));
                }

                let Some(token_path) = find_isolated_agy_token_file(scratch.path(), None) else {
                    return Ok(Some(HeadlessLoginResult::FallbackInteractive));
                };
                let credential_raw = fs::read_to_string(&token_path)
                    .map_err(|e| format!("Failed reading new Antigravity token: {e}"))?;
                return Ok(Some(HeadlessLoginResult::Completed {
                    credential_raw,
                    plan_tier: None,
                }));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                drop(spinner);
                return Err(format!("Failed waiting for 'agy login': {e}"));
            }
        }
    }
}

pub fn run_agy_headless_login(
    scratch_parent: &Path,
    opts: RenderOptions,
) -> Result<HeadlessLoginResult, String> {
    if is_remote_headless_session() {
        return Ok(HeadlessLoginResult::NoBrowser);
    }
    if let Some(res) = run_agy_cli_login(scratch_parent, opts)? {
        return Ok(res);
    }
    run_agy_acp_login(scratch_parent, opts)
}

fn run_agy_acp_login(
    scratch_parent: &Path,
    opts: RenderOptions,
) -> Result<HeadlessLoginResult, String> {
    let scratch = ScratchDir::create(scratch_parent, "agy-login")?;
    let gemini_dir = scratch.path().join("gemini");
    fs::create_dir_all(&gemini_dir)
        .map_err(|e| format!("Failed to create isolated agy login dir: {e}"))?;
    let gemini_str = gemini_dir.to_string_lossy().to_string();

    #[cfg(unix)]
    let (shim_bin_dir, shim_path, captured_url_file) =
        install_unix_url_capture_shim(scratch.path())?;

    let mut cmd = build_cli_command(
        "agy",
        &[
            "acp",
            "--disable-telemetry",
            "--gemini-dir",
            &gemini_str,
            "--app-data-dir",
            "antigravity-acp",
        ],
    );
    #[cfg(unix)]
    apply_isolated_agy_login_env(&mut cmd, scratch.path(), Some((&shim_bin_dir, &shim_path)));
    #[cfg(not(unix))]
    apply_isolated_agy_login_env(&mut cmd, scratch.path());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut guard = ChildGuard(cmd.spawn().map_err(|e| {
        format!("Failed to launch 'agy' (is Antigravity CLI installed and on PATH?): {e}")
    })?);
    let mut stdin = guard
        .0
        .stdin
        .take()
        .ok_or_else(|| "Failed to open stdin for 'agy acp'".to_string())?;
    let stdout = guard
        .0
        .stdout
        .take()
        .ok_or_else(|| "Failed to open stdout for 'agy acp'".to_string())?;

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let cancel = LoginCancelGuard::install();
    let send = |stdin: &mut std::process::ChildStdin, msg: serde_json::Value| -> Result<(), String> {
        writeln!(stdin, "{msg}")
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("Failed writing to 'agy acp': {e}"))
    };

    // 1. Initialize ACP session
    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": 1, "clientCapabilities": {} }
        }),
    )?;

    let init_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if cancel.is_cancelled() {
            return Ok(HeadlessLoginResult::Cancelled);
        }
        if Instant::now() >= init_deadline {
            return Ok(HeadlessLoginResult::FallbackInteractive);
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.starts_with('{') {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                        if val.get("id").and_then(|v| v.as_u64()) == Some(1) {
                            if val.get("error").is_some() {
                                return Ok(HeadlessLoginResult::FallbackInteractive);
                            }
                            break;
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(HeadlessLoginResult::FallbackInteractive);
            }
        }
    }

    // 2. Trigger Google browser OAuth directly via ACP `authenticate` (no TUI!)
    send(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "authenticate",
            "params": { "methodId": "oauth-personal" }
        }),
    )?;

    let auth_started = Instant::now();
    let mut panel_shown = false;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut seen_url_count = 0usize;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut captured_url: Option<String> = None;
    let mut spinner: Option<Spinner> = None;

    let auth_resp = loop {
        if cancel.is_cancelled() {
            drop(spinner);
            drop(guard);
            return Ok(HeadlessLoginResult::Cancelled);
        }

        #[cfg(unix)]
        if let Ok(raw_log) = fs::read_to_string(&captured_url_file) {
            let new_urls: Vec<String> = raw_log
                .lines()
                .skip(seen_url_count)
                .map(|l| l.trim().to_owned())
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                .collect();
            if !new_urls.is_empty() {
                seen_url_count = raw_log.lines().count();
                for url in new_urls {
                    open_url_in_real_user_browser(&url);
                    captured_url = Some(url.clone());
                    if panel_shown {
                        drop(spinner);
                        println!("  {} {}", paint("Browser URL:", GRAY, opts), paint(&url, DIM, opts));
                        spinner = Some(Spinner::start("Waiting for Google sign-in..."));
                    }
                }
            }
        }

        if !panel_shown
            && (seen_url_count > 0 || auth_started.elapsed() >= Duration::from_millis(1200))
        {
            panel_shown = true;
            let lines = vec![
                "  Browser opened for Google sign-in. Complete login in your browser.".to_owned(),
                format!(
                    "  {}",
                    paint(
                        "agent-auth will save automatically · Ctrl+C cancels safely.",
                        DIM,
                        opts
                    )
                ),
            ];
            print_login_panel("Antigravity Login", &lines, opts);
            if let Some(u) = &captured_url {
                println!("  {} {}", paint("Fallback URL:", GRAY, opts), paint(u, DIM, opts));
            }
            spinner = Some(Spinner::start("Waiting for Google sign-in..."));
        }

        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.starts_with('{') {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                        if val.get("id").and_then(|v| v.as_u64()) == Some(2) {
                            break val;
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(spinner);
                return Ok(HeadlessLoginResult::Cancelled);
            }
        }
    };
    drop(spinner);

    if let Some(err) = auth_resp.get("error") {
        let msg = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Antigravity sign-in failed");
        let lower = msg.to_lowercase();
        if lower.contains("cancel") {
            return Ok(HeadlessLoginResult::Cancelled);
        }
        if lower.contains("no browser") || lower.contains("ssh") {
            return Ok(HeadlessLoginResult::NoBrowser);
        }
        return Err(format!("Antigravity login failed: {msg}"));
    }

    let Some(token_path) = find_isolated_agy_token_file(scratch.path(), Some(&gemini_dir)) else {
        // E.g. if platform keyring unexpectedly short-circuited without writing isolated file
        return Ok(HeadlessLoginResult::FallbackInteractive);
    };
    let credential_raw = fs::read_to_string(&token_path)
        .map_err(|e| format!("Failed reading new Antigravity token: {e}"))?;
    let plan_tier = crate::quota::parse_acp_tier_from_response(&auth_resp);

    Ok(HeadlessLoginResult::Completed {
        credential_raw,
        plan_tier,
    })
}

/// Headless SSH/no-browser fallback using `agy login --no-browser` (with legacy `agy acp --login`
/// fallback for older `agy` versions).
pub fn run_agy_terminal_code_login(scratch_parent: &Path) -> Result<HeadlessLoginResult, String> {
    let scratch = ScratchDir::create(scratch_parent, "agy-code-login")?;

    // Prefer `agy login --no-browser` (agy >= 1.6)
    let started = Instant::now();
    let mut cli_cmd = build_cli_command("agy", &["login", "--no-browser"]);
    #[cfg(unix)]
    apply_isolated_agy_login_env(&mut cli_cmd, scratch.path(), None);
    #[cfg(not(unix))]
    apply_isolated_agy_login_env(&mut cli_cmd, scratch.path());
    cli_cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let cli_status = cli_cmd
        .status()
        .map_err(|e| format!("Failed to launch 'agy login --no-browser': {e}"))?;
    if cli_status.success() {
        if let Some(token_path) = find_isolated_agy_token_file(scratch.path(), None) {
            let credential_raw = fs::read_to_string(&token_path)
                .map_err(|e| format!("Failed reading new Antigravity token: {e}"))?;
            return Ok(HeadlessLoginResult::Completed {
                credential_raw,
                plan_tier: None,
            });
        }
    }
    // If `agy login --no-browser` ran for >=2s, the user cancelled or failed interactively.
    if started.elapsed() >= Duration::from_secs(2) {
        return Ok(HeadlessLoginResult::Cancelled);
    }

    // Legacy fallback for older `agy` versions without `agy login --no-browser`
    let gemini_dir = scratch.path().join("gemini");
    fs::create_dir_all(&gemini_dir)
        .map_err(|e| format!("Failed to create isolated agy login dir: {e}"))?;
    let gemini_str = gemini_dir.to_string_lossy().to_string();

    let mut cmd = build_cli_command(
        "agy",
        &[
            "acp",
            "--login",
            "--gemini-dir",
            &gemini_str,
            "--app-data-dir",
            "antigravity-acp",
        ],
    );
    #[cfg(unix)]
    apply_isolated_agy_login_env(&mut cmd, scratch.path(), None);
    #[cfg(not(unix))]
    apply_isolated_agy_login_env(&mut cmd, scratch.path());
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let status = cmd
        .status()
        .map_err(|e| format!("Failed to launch 'agy acp --login': {e}"))?;
    if !status.success() {
        return Ok(HeadlessLoginResult::Cancelled);
    }

    let Some(token_path) = find_isolated_agy_token_file(scratch.path(), Some(&gemini_dir)) else {
        return Ok(HeadlessLoginResult::Cancelled);
    };
    let credential_raw = fs::read_to_string(&token_path)
        .map_err(|e| format!("Failed reading new Antigravity token: {e}"))?;
    Ok(HeadlessLoginResult::Completed {
        credential_raw,
        plan_tier: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_ansi_and_extract_codex_urls_and_device_code() {
        let device_out = "\nWelcome to Codex [v\x1b[90m0.173.0\x1b[0m]\n\
            1. Open this link in your browser\n\
               \x1b[94mhttps://auth.openai.com/codex/device\x1b[0m\n\
            2. Enter this one-time code\n\
               \x1b[94mF2FP-943AS\x1b[0m\n";
        assert_eq!(
            extract_first_https_url(device_out).as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        assert_eq!(
            extract_device_code(device_out).as_deref(),
            Some("F2FP-943AS")
        );

        let browser_err = "Starting local login server on http://localhost:1455.\n\
            https://auth.openai.com/oauth/authorize?client_id=abc&state=xyz\n";
        assert_eq!(
            extract_first_https_url(browser_err).as_deref(),
            Some("https://auth.openai.com/oauth/authorize?client_id=abc&state=xyz")
        );
        assert_eq!(extract_device_code(browser_err), None);
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_url_capture_shim_records_multiple_urls_in_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (_bin_dir, shim_path, url_log) = install_unix_url_capture_shim(tmp.path()).unwrap();

        let status1 = Command::new(&shim_path)
            .arg("http://127.0.0.1:42931/onboarding?login=true&acpOnboarding=1")
            .status()
            .unwrap();
        assert!(status1.success());

        let status2 = Command::new(&shim_path)
            .arg("https://accounts.google.com/o/oauth2/auth?client_id=abc&state=xyz")
            .status()
            .unwrap();
        assert!(status2.success());

        let lines: Vec<String> = fs::read_to_string(&url_log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            lines,
            vec![
                "http://127.0.0.1:42931/onboarding?login=true&acpOnboarding=1",
                "https://accounts.google.com/o/oauth2/auth?client_id=abc&state=xyz",
            ]
        );
    }

    #[test]
    fn test_find_isolated_agy_token_file_and_no_browser_detection() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert_eq!(find_isolated_agy_token_file(tmp.path(), None), None);

        let cli_dir = tmp.path().join(".gemini").join("antigravity-cli");
        fs::create_dir_all(&cli_dir).unwrap();
        let legacy = cli_dir.join("antigravity-oauth-token");
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(
            find_isolated_agy_token_file(tmp.path(), None).as_deref(),
            Some(legacy.as_path())
        );

        let unified = cli_dir.join("antigravity-oauth-token-unified");
        fs::write(&unified, "{}").unwrap();
        assert_eq!(
            find_isolated_agy_token_file(tmp.path(), None).as_deref(),
            Some(unified.as_path())
        );

        assert!(is_no_browser_message(
            "Browser sign-in isn't available here (remote SSH session detected); switching to manual code entry."
        ));
        assert!(!is_no_browser_message("Opening your browser to sign in with Google..."));
    }
}
