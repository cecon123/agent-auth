use agent_auth::app::{App, ListRefreshMode, LoginOutcome};
use agent_auth::cli::{
    AgyCommands, AliasAction, Cli, CodexCommands, Commands, normalize_multicall_args,
};
use agent_auth::codex::UreqCodexApi;
use agent_auth::codex_app::{CodexApp, CodexRefreshMode};
use agent_auth::desktop::PlatformDesktopControl;
use agent_auth::login::{
    HeadlessLoginResult, run_agy_headless_login, run_agy_terminal_code_login,
    run_codex_headless_login,
};
use agent_auth::quota::{AgyPtyProber, write_capture_atomic};
use agent_auth::render::{
    ProviderListView, RenderOptions, Spinner, pick_account_interactive,
    pick_accounts_multi_interactive, render_account_card, render_provider_list,
    render_section_header,
};
use agent_auth::secret::platform_secret_store;
use agent_auth::store::{
    AccountRecord, BgRefreshLock, ConfigPaths, has_cached_quota, has_stale_accounts,
};
use agent_auth::update::run_update;
use chrono::{DateTime, Local, Utc};
use clap::{CommandFactory, Parser};
use dialoguer::Confirm;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const AGY_STALE_SECS: i64 = 180;
const CODEX_STALE_SECS: i64 = 60;

fn spawn_bg_refresh(target: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["_bg-refresh", target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Detach into its own session so the parent shell prompt returns immediately
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x00000008;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();
}

fn print_bg_refresh_note(opts: RenderOptions) {
    if opts.color {
        println!("\x1b[90m↻ Refreshing stale quotas in background (pass --refresh to wait)\x1b[0m");
    } else {
        println!("↻ Refreshing stale quotas in background (pass --refresh to wait)");
    }
}

fn render_opts() -> RenderOptions {
    let no_color = std::env::var_os("NO_COLOR").is_some();
    RenderOptions {
        color: !no_color && io::stdout().is_terminal(),
    }
}

#[cfg(unix)]
struct CtrlCGuard {
    prev: libc::sighandler_t,
}

#[cfg(unix)]
impl CtrlCGuard {
    fn new() -> Self {
        let prev = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        Self { prev }
    }
}

#[cfg(unix)]
impl Drop for CtrlCGuard {
    fn drop(&mut self) {
        unsafe {
            libc::signal(libc::SIGINT, self.prev);
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn windows_ctrl_c_handler(ctrl_type: u32) -> i32 {
    if ctrl_type == 0 { 1 } else { 0 }
}

#[cfg(windows)]
struct CtrlCGuard;

#[cfg(windows)]
impl CtrlCGuard {
    fn new() -> Self {
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(windows_ctrl_c_handler),
                1,
            );
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for CtrlCGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(windows_ctrl_c_handler),
                0,
            );
        }
    }
}

fn run_interactive_cmd(program: &str, args: &[&str], friendly_name: &str) -> Result<(), String> {
    #[cfg(windows)]
    let mut cmd = {
        let mut use_cmd_shim = false;
        let mut resolved = None;
        if let Ok(path_var) = std::env::var("PATH") {
            let exe_name = format!("{program}.exe");
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(&exe_name);
                if cand.is_file() {
                    resolved = Some(cand);
                    break;
                }
            }
            if resolved.is_none() {
                for dir in std::env::split_paths(&path_var) {
                    if dir.join(format!("{program}.cmd")).is_file()
                        || dir.join(format!("{program}.bat")).is_file()
                    {
                        use_cmd_shim = true;
                        break;
                    }
                }
            }
        }
        if use_cmd_shim {
            let mut c = Command::new("cmd.exe");
            c.arg("/C").arg(program).args(args);
            c
        } else if let Some(exe) = resolved {
            let mut c = Command::new(exe);
            c.args(args);
            c
        } else {
            let mut c = Command::new(program);
            c.args(args);
            c
        }
    };

    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new(program);
        c.args(args);
        c
    };

    cmd.stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch '{program}' (is {friendly_name} installed in PATH?): {e}"))?;
    let _ = child.wait();
    Ok(())
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(val)
        .map_err(|e| format!("Failed to serialize JSON output: {e}"))?;
    println!("{s}");
    Ok(())
}

fn pick_single_account(
    prompt: &str,
    accounts: &[AccountRecord],
    active_id: Option<&str>,
    usage_hint: &str,
) -> Result<Option<String>, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(format!("Missing account selector in non-interactive mode. Usage: {usage_hint}"));
    }
    if accounts.is_empty() {
        return Err("No saved accounts available.".into());
    }
    let opts = RenderOptions {
        color: std::env::var_os("NO_COLOR").is_none() && io::stderr().is_terminal(),
    };
    let chosen = pick_account_interactive(prompt, accounts, active_id, Utc::now(), opts)?;
    Ok(chosen.map(|idx| (idx + 1).to_string()))
}

fn pick_multiple_accounts(
    prompt: &str,
    accounts: &[AccountRecord],
    active_id: Option<&str>,
    usage_hint: &str,
) -> Result<Option<Vec<String>>, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(format!("Missing account selector in non-interactive mode. Usage: {usage_hint}"));
    }
    if accounts.is_empty() {
        return Err("No saved accounts to remove.".into());
    }
    let opts = RenderOptions {
        color: std::env::var_os("NO_COLOR").is_none() && io::stderr().is_terminal(),
    };
    let chosen = pick_accounts_multi_interactive(prompt, accounts, active_id, Utc::now(), opts)?;
    Ok(chosen.map(|idxs| idxs.into_iter().map(|i| (i + 1).to_string()).collect()))
}

fn confirm_remove_all(provider_name: &str, yes: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() {
        return Err("Refusing 'remove --all' without --yes in non-interactive mode.".into());
    }
    Confirm::new()
        .with_prompt(format!("Remove ALL saved {provider_name} accounts from agent-auth?"))
        .default(false)
        .interact()
        .map_err(|e| format!("Confirmation failed: {e}"))
}

fn print_status_block(
    title: &str,
    provider_cmd: &str,
    report: &agent_auth::app::StatusReport,
    show_desktop: bool,
    now: DateTime<Utc>,
    opts: RenderOptions,
) {
    print!("{}", render_section_header(title, report.total_saved, now, opts));
    for w in &report.warnings {
        eprintln!("Warning ({provider_cmd}): {w}");
    }
    match (&report.active_account, &report.active_email) {
        (Some(acc), _) => {
            let row = report.active_row_number.unwrap_or(1);
            print!("{}", render_account_card(row, acc, true, now, opts));
        }
        (None, Some(email)) => {
            let temp_acc = AccountRecord {
                id: email.clone(),
                email: email.clone(),
                alias: None,
                auth_method: None,
                plan_tier: report.unsaved_plan_tier.clone(),
                account_name: None,
                quota: report.unsaved_quota.clone(),
                saved_at: now,
                last_used_at: Some(now),
            };
            println!(
                "  Active session is not saved yet (run 'agent-auth {provider_cmd} save')."
            );
            print!("{}", render_account_card(0, &temp_acc, true, now, opts));
        }
        (None, None) => {
            println!("  No active session found.");
        }
    }
    let tok = report
        .token_status
        .map(|s| format!("{s:?}").to_lowercase())
        .unwrap_or_else(|| "none".into());
    if show_desktop {
        let desktop_state = if report.desktop_running { "running" } else { "not running" };
        println!(
            "  Saved: {} · Token: {} · Desktop: {}\n",
            report.total_saved, tok, desktop_state
        );
    } else {
        println!("  Saved: {} · Token: {}\n", report.total_saved, tok);
    }
}

fn run() -> Result<(), String> {
    let args = normalize_multicall_args(std::env::args());
    let cli = Cli::parse_from(args);

    if let Commands::Capture { output } = cli.command {
        let mut buf = Vec::new();
        io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed to read stdin: {e}"))?;
        write_capture_atomic(&output, &buf)?;
        return Ok(());
    }

    if let Commands::Completion { shell } = cli.command {
        let mut cmd = Cli::command();
        clap_complete::generate(shell, &mut cmd, "agent-auth", &mut io::stdout());
        return Ok(());
    }

    if let Commands::Update {
        check,
        version,
        force,
        json,
    } = cli.command
    {
        let spinner = (!json).then(|| Spinner::start("Checking GitHub Releases for agent-auth..."));
        let outcome = run_update(check, version.as_deref(), force)?;
        drop(spinner);
        if json {
            print_json(&outcome)?;
        } else if outcome.updated {
            println!(
                "Updated agent-auth v{} -> v{} ({})",
                outcome.current_version, outcome.latest_version, outcome.binary_path
            );
        } else if outcome.check_only
            && agent_auth::update::is_newer_version(
                &outcome.current_version,
                &outcome.latest_version,
            )
        {
            println!(
                "Update available: v{} -> v{} (run 'agent-auth update' to install)",
                outcome.current_version, outcome.latest_version
            );
        } else {
            println!(
                "agent-auth is already up to date (v{}).",
                outcome.current_version
            );
        }
        return Ok(());
    }

    let paths = ConfigPaths::from_env()?;
    let secrets = platform_secret_store();
    let desktop = PlatformDesktopControl::new(paths.desktop_singleton_lock.clone());
    let prober = AgyPtyProber::default();
    let codex_api = UreqCodexApi::default();
    let scratch_root = paths
        .registry_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let agy = App::new(paths.clone(), &secrets, &desktop, &prober);
    let codex = CodexApp::new(paths, &secrets, &codex_api);
    let now = Utc::now();
    let opts = render_opts();

    match cli.command {
        Commands::List {
            active,
            refresh,
            refresh_all,
            cached,
            local,
            force,
            json,
        } => {
            let explicit_sync = refresh || refresh_all || local;
            let mut bg_triggered = false;
            let (agy_state, codex_state) = if !cached && !explicit_sync && !json {
                // Stale-While-Revalidate: return cached snapshot instantaneously (~10ms) and
                // refresh stale accounts silently in a detached background worker.
                let agy_cached = agy.list_state(ListRefreshMode::Cached, false, now)?;
                let codex_cached = codex.list_state(CodexRefreshMode::Cached, now)?;
                let agy_needs_sync =
                    !agy_cached.accounts.is_empty() && !has_cached_quota(&agy_cached.accounts);
                let codex_needs_sync =
                    !codex_cached.accounts.is_empty() && !has_cached_quota(&codex_cached.accounts);
                if agy_needs_sync || codex_needs_sync {
                    let agy_bg_stale = !agy_needs_sync
                        && has_stale_accounts(&agy_cached.accounts, AGY_STALE_SECS, now);
                    let codex_bg_stale = !codex_needs_sync
                        && has_stale_accounts(&codex_cached.accounts, CODEX_STALE_SECS, now);
                    let spinner = Some(Spinner::start("Checking Antigravity & Codex quotas..."));
                    let (a_res, c_res) = std::thread::scope(|s| {
                        let ha = s.spawn(|| {
                            if agy_needs_sync {
                                agy.list_state(ListRefreshMode::AutoStale60s, force, now)
                            } else {
                                Ok(agy_cached)
                            }
                        });
                        let hc = s.spawn(|| {
                            if codex_needs_sync {
                                codex.list_state(CodexRefreshMode::AutoStale60s, now)
                            } else {
                                Ok(codex_cached)
                            }
                        });
                        (
                            ha.join()
                                .unwrap_or_else(|_| Err("Antigravity worker panicked".into())),
                            hc.join()
                                .unwrap_or_else(|_| Err("Codex worker panicked".into())),
                        )
                    });
                    drop(spinner);
                    if agy_bg_stale {
                        spawn_bg_refresh("agy");
                        bg_triggered = true;
                    } else if codex_bg_stale {
                        spawn_bg_refresh("codex");
                        bg_triggered = true;
                    }
                    (a_res?, c_res?)
                } else {
                    let agy_stale = has_stale_accounts(&agy_cached.accounts, AGY_STALE_SECS, now);
                    let codex_stale =
                        has_stale_accounts(&codex_cached.accounts, CODEX_STALE_SECS, now);
                    match (agy_stale, codex_stale) {
                        (true, true) => {
                            spawn_bg_refresh("all");
                            bg_triggered = true;
                        }
                        (true, false) => {
                            spawn_bg_refresh("agy");
                            bg_triggered = true;
                        }
                        (false, true) => {
                            spawn_bg_refresh("codex");
                            bg_triggered = true;
                        }
                        (false, false) => {}
                    }
                    (agy_cached, codex_cached)
                }
            } else {
                let agy_mode = if cached {
                    ListRefreshMode::Cached
                } else if refresh_all {
                    ListRefreshMode::RefreshAll
                } else if refresh {
                    ListRefreshMode::RefreshActive
                } else {
                    ListRefreshMode::AutoStale60s
                };
                let codex_mode = if cached {
                    CodexRefreshMode::Cached
                } else if local {
                    CodexRefreshMode::Local
                } else if refresh || refresh_all {
                    CodexRefreshMode::ForceAll
                } else {
                    CodexRefreshMode::AutoStale60s
                };

                let spinner = (!json && !cached)
                    .then(|| Spinner::start("Checking Antigravity & Codex quotas..."));
                let (agy_state_res, codex_state_res) = std::thread::scope(|s| {
                    let h_agy = s.spawn(|| agy.list_state(agy_mode, force, now));
                    let h_codex = s.spawn(|| codex.list_state(codex_mode, now));
                    let a = h_agy
                        .join()
                        .unwrap_or_else(|_| Err("Antigravity worker panicked".into()));
                    let c = h_codex
                        .join()
                        .unwrap_or_else(|_| Err("Codex worker panicked".into()));
                    (a, c)
                });
                drop(spinner);
                (agy_state_res?, codex_state_res?)
            };

            if json {
                if active {
                    let agy_filtered: Vec<&AccountRecord> = agy_state
                        .accounts
                        .iter()
                        .filter(|a| agy_state.active_id.as_deref() == Some(a.id.as_str()))
                        .collect();
                    let codex_filtered: Vec<&AccountRecord> = codex_state
                        .accounts
                        .iter()
                        .filter(|a| codex_state.active_id.as_deref() == Some(a.id.as_str()))
                        .collect();
                    print_json(&serde_json::json!({
                        "agy": {
                            "active_id": agy_state.active_id,
                            "unsaved_active_email": agy_state.unsaved_active_email,
                            "accounts": agy_filtered,
                            "warnings": agy_state.warnings,
                        },
                        "codex": {
                            "active_id": codex_state.active_id,
                            "unsaved_active_email": codex_state.unsaved_active_email,
                            "accounts": codex_filtered,
                            "warnings": codex_state.warnings,
                        },
                    }))?;
                } else {
                    print_json(&serde_json::json!({
                        "agy": agy_state,
                        "codex": codex_state,
                    }))?;
                }
                return Ok(());
            }

            for w in &agy_state.warnings {
                eprintln!("Warning (agy): {w}");
            }
            for w in &codex_state.warnings {
                eprintln!("Warning (codex): {w}");
            }

            if active {
                print!("{}", render_section_header("Antigravity Quota", agy_state.accounts.len(), now, opts));
                if let Some((i, a)) = agy_state
                    .accounts
                    .iter()
                    .enumerate()
                    .find(|(_, a)| agy_state.active_id.as_deref() == Some(a.id.as_str()))
                {
                    print!("{}", render_account_card(i + 1, a, true, now, opts));
                } else if let Some(em) = &agy_state.unsaved_active_email {
                    println!("  Active session ({em}) is not saved yet (run 'agent-auth agy save').");
                } else {
                    println!("  No active Antigravity session.");
                }
                println!();

                print!("{}", render_section_header("Codex Quota", codex_state.accounts.len(), now, opts));
                if let Some((i, a)) = codex_state
                    .accounts
                    .iter()
                    .enumerate()
                    .find(|(_, a)| codex_state.active_id.as_deref() == Some(a.id.as_str()))
                {
                    print!("{}", render_account_card(i + 1, a, true, now, opts));
                } else if let Some(em) = &codex_state.unsaved_active_email {
                    println!("  Active session ({em}) is not saved yet (run 'agent-auth codex save').");
                } else {
                    println!("  No active Codex session.");
                }
            } else {
                print!(
                    "{}",
                    render_provider_list(
                        &ProviderListView {
                            provider_title: "Antigravity Quota",
                            provider_cmd: "agy",
                            accounts: &agy_state.accounts,
                            active_id: agy_state.active_id.as_deref(),
                            unsaved_active_email: agy_state.unsaved_active_email.as_deref(),
                            show_tip: false,
                        },
                        now,
                        opts,
                    )
                );
                println!();
                print!(
                    "{}",
                    render_provider_list(
                        &ProviderListView {
                            provider_title: "Codex Quota",
                            provider_cmd: "codex",
                            accounts: &codex_state.accounts,
                            active_id: codex_state.active_id.as_deref(),
                            unsaved_active_email: codex_state.unsaved_active_email.as_deref(),
                            show_tip: false,
                        },
                        now,
                        opts,
                    )
                );
                println!("\nTip: 'agent-auth agy switch' · 'agent-auth codex switch' · 'agent-auth codex import'");
            }
            if bg_triggered {
                print_bg_refresh_note(opts);
            }
        }

        Commands::Status {
            cached,
            local,
            json,
        } => {
            let spinner = (!json && !cached)
                .then(|| Spinner::start("Checking active Antigravity & Codex status..."));
            let (agy_status_res, codex_status_res) = std::thread::scope(|s| {
                let h_agy = s.spawn(|| agy.status(cached, now));
                let h_codex = s.spawn(|| codex.status(cached, local, now));
                let a = h_agy
                    .join()
                    .unwrap_or_else(|_| Err("Antigravity status worker panicked".into()));
                let c = h_codex
                    .join()
                    .unwrap_or_else(|_| Err("Codex status worker panicked".into()));
                (a, c)
            });
            drop(spinner);
            let agy_status = agy_status_res?;
            let codex_status = codex_status_res?;
            if json {
                print_json(&serde_json::json!({
                    "agy": agy_status,
                    "codex": codex_status,
                }))?;
            } else {
                print_status_block("Antigravity Quota", "agy", &agy_status, true, now, opts);
                print_status_block("Codex Quota", "codex", &codex_status, false, now, opts);
            }
        }

        Commands::Refresh {
            all,
            local,
            force,
            json,
        } => {
            let spinner = (!json).then(|| Spinner::start("Refreshing Antigravity & Codex quotas..."));
            let (agy_res, codex_res) = std::thread::scope(|s| {
                let h_agy = s.spawn(|| agy.refresh(None, all, force, now));
                let h_codex = s.spawn(|| codex.refresh(None, true, local, now));
                let a = h_agy
                    .join()
                    .unwrap_or_else(|_| Err("Antigravity refresh worker panicked".into()));
                let c = h_codex
                    .join()
                    .unwrap_or_else(|_| Err("Codex refresh worker panicked".into()));
                (a, c)
            });
            drop(spinner);
            if json {
                print_json(&serde_json::json!({
                    "agy": agy_res.as_ref().ok(),
                    "agy_error": agy_res.as_ref().err(),
                    "codex": codex_res.as_ref().ok(),
                    "codex_error": codex_res.as_ref().err(),
                }))?;
                return Ok(());
            }
            match agy_res {
                Ok(s) => {
                    if !s.refreshed_emails.is_empty() {
                        println!("Antigravity refreshed: {}", s.refreshed_emails.join(", "));
                    }
                    for w in s.warnings {
                        eprintln!("Warning (agy): {w}");
                    }
                }
                Err(e) => eprintln!("Note (agy): {e}"),
            }
            match codex_res {
                Ok(s) => {
                    if !s.refreshed_emails.is_empty() {
                        println!("Codex refreshed: {}", s.refreshed_emails.join(", "));
                    }
                    for w in s.warnings {
                        eprintln!("Warning (codex): {w}");
                    }
                }
                Err(e) => eprintln!("Note (codex): {e}"),
            }
        }

        Commands::Agy { command } => handle_agy(command, &agy, &scratch_root, now, opts)?,
        Commands::Codex { command } => handle_codex(command, &codex, &scratch_root, now, opts)?,
        Commands::Import {
            path,
            from_t3: _,
            no_refresh,
            json,
        } => {
            let spinner = (!json).then(|| {
                Spinner::start(if no_refresh {
                    "Importing accounts from T3 Code..."
                } else {
                    "Importing accounts from T3 Code & fetching quotas..."
                })
            });
            let path_ref = path.as_deref();
            let (agy_res, codex_res) = std::thread::scope(|s| {
                let h_agy = s.spawn(|| agy.import_path(path_ref, true, None, !no_refresh, now));
                let h_codex = s.spawn(|| codex.import_from_t3(path_ref, !no_refresh, now));
                let a = h_agy
                    .join()
                    .unwrap_or_else(|_| Err("Antigravity T3 import worker panicked".into()));
                let c = h_codex
                    .join()
                    .unwrap_or_else(|_| Err("Codex T3 import worker panicked".into()));
                (a, c)
            });
            drop(spinner);

            if json {
                print_json(&serde_json::json!({
                    "agy": agy_res.as_ref().ok(),
                    "agy_error": agy_res.as_ref().err(),
                    "codex": codex_res.as_ref().ok(),
                    "codex_error": codex_res.as_ref().err(),
                }))?;
                return Ok(());
            }

            if let (Err(e), Err(_)) = (&agy_res, &codex_res) {
                return Err(e.clone());
            }
            match agy_res {
                Ok(r) => {
                    println!(
                        "Antigravity (T3 Code): {} imported, {} updated, {} skipped.",
                        r.imported.len(),
                        r.updated.len(),
                        r.skipped.len()
                    );
                    for s in r.skipped {
                        eprintln!("Skipped (agy): {s}");
                    }
                    for w in r.warnings {
                        eprintln!("Warning (agy): {w}");
                    }
                }
                Err(e) => eprintln!("Note (agy): {e}"),
            }
            match codex_res {
                Ok(r) => {
                    println!(
                        "Codex (T3 Code): {} imported, {} updated, {} skipped.",
                        r.imported.len(),
                        r.updated.len(),
                        r.skipped.len()
                    );
                    for s in r.skipped {
                        eprintln!("Skipped (codex): {s}");
                    }
                    for w in r.warnings {
                        eprintln!("Warning (codex): {w}");
                    }
                }
                Err(e) => eprintln!("Note (codex): {e}"),
            }
        }
        Commands::BgRefresh { target } => {
            let now = Utc::now();
            match target.as_str() {
                "agy" => {
                    if let Some(_lock) = BgRefreshLock::try_acquire(&scratch_root, "agy", 60) {
                        let _ = agy.list_state(ListRefreshMode::AutoStale60s, false, now);
                    }
                }
                "codex" => {
                    if let Some(_lock) = BgRefreshLock::try_acquire(&scratch_root, "codex", 60) {
                        let _ = codex.list_state(CodexRefreshMode::AutoStale60s, now);
                    }
                }
                _ => {
                    // Acquire per-provider locks independently so "all" properly deduplicates
                    // against concurrent "agy" and "codex" background workers.
                    let agy_lock = BgRefreshLock::try_acquire(&scratch_root, "agy", 60);
                    let codex_lock = BgRefreshLock::try_acquire(&scratch_root, "codex", 60);
                    std::thread::scope(|s| {
                        let ha = agy_lock.map(|_l| {
                            s.spawn(move || {
                                let _keep = _l;
                                let _ = agy.list_state(ListRefreshMode::AutoStale60s, false, now);
                            })
                        });
                        let hc = codex_lock.map(|_l| {
                            s.spawn(move || {
                                let _keep = _l;
                                let _ = codex.list_state(CodexRefreshMode::AutoStale60s, now);
                            })
                        });
                        if let Some(h) = ha {
                            let _ = h.join();
                        }
                        if let Some(h) = hc {
                            let _ = h.join();
                        }
                    });
                }
            }
        }
        Commands::Completion { .. } | Commands::Update { .. } | Commands::Capture { .. } => {
            unreachable!()
        }
    }

    Ok(())
}

fn handle_agy(
    command: AgyCommands,
    app: &App<'_, agent_auth::secret::PlatformSecretStore, PlatformDesktopControl, AgyPtyProber>,
    scratch_root: &Path,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> Result<(), String> {
    match command {
        AgyCommands::List {
            active,
            refresh,
            refresh_all,
            cached,
            force,
            json,
        } => {
            let mut bg_triggered = false;
            let state = if !cached && !refresh && !refresh_all && !json {
                let cached_state = app.list_state(ListRefreshMode::Cached, false, now)?;
                if !cached_state.accounts.is_empty() && !has_cached_quota(&cached_state.accounts) {
                    let spinner = Spinner::start("Checking Antigravity quotas...");
                    let fresh = app.list_state(ListRefreshMode::AutoStale60s, force, now)?;
                    drop(spinner);
                    fresh
                } else {
                    if has_stale_accounts(&cached_state.accounts, AGY_STALE_SECS, now) {
                        spawn_bg_refresh("agy");
                        bg_triggered = true;
                    }
                    cached_state
                }
            } else {
                let mode = if cached {
                    ListRefreshMode::Cached
                } else if refresh_all {
                    ListRefreshMode::RefreshAll
                } else if refresh {
                    ListRefreshMode::RefreshActive
                } else {
                    ListRefreshMode::AutoStale60s
                };
                let spinner = (!json && mode != ListRefreshMode::Cached)
                    .then(|| Spinner::start("Checking Antigravity quotas..."));
                let fresh = app.list_state(mode, force, now)?;
                drop(spinner);
                fresh
            };
            if json {
                if active {
                    let filtered: Vec<&AccountRecord> = state
                        .accounts
                        .iter()
                        .filter(|a| state.active_id.as_deref() == Some(a.id.as_str()))
                        .collect();
                    print_json(&serde_json::json!({
                        "active_id": state.active_id,
                        "unsaved_active_email": state.unsaved_active_email,
                        "accounts": filtered,
                        "warnings": state.warnings,
                    }))?;
                } else {
                    print_json(&state)?;
                }
                return Ok(());
            }
            for w in &state.warnings {
                eprintln!("Warning: {w}");
            }
            if active {
                if let Some((idx, acc)) = state
                    .accounts
                    .iter()
                    .enumerate()
                    .find(|(_, a)| state.active_id.as_deref() == Some(a.id.as_str()))
                {
                    print!("{}", render_account_card(idx + 1, acc, true, now, opts));
                } else if let Some(email) = state.unsaved_active_email {
                    println!("Active session ({email}) is not saved yet. Run 'agent-auth agy save'.");
                } else {
                    println!("No active Antigravity session found.");
                }
            } else {
                print!(
                    "{}",
                    render_provider_list(
                        &ProviderListView {
                            provider_title: "Antigravity Quota",
                            provider_cmd: "agy",
                            accounts: &state.accounts,
                            active_id: state.active_id.as_deref(),
                            unsaved_active_email: state.unsaved_active_email.as_deref(),
                            show_tip: true,
                        },
                        now,
                        opts,
                    )
                );
            }
            if bg_triggered {
                print_bg_refresh_note(opts);
            }
        }

        AgyCommands::Save {
            alias,
            no_refresh,
            json,
        } => {
            let spinner = (!json && !no_refresh)
                .then(|| Spinner::start("Saving Antigravity account and fetching quota..."));
            let res = app.save_current(alias.as_deref(), !no_refresh, now)?;
            drop(spinner);
            if json {
                print_json(&res)?;
            } else {
                let verb = if res.updated_existing { "Updated" } else { "Saved" };
                let al = res
                    .account
                    .alias
                    .as_deref()
                    .map(|a| format!(" (alias: {a})"))
                    .unwrap_or_default();
                println!("{verb} agy row {:02}: {}{al}", res.row_number, res.account.email);
                if let Some(w) = res.quota_warning {
                    eprintln!("Note: could not fetch quota ({w})");
                }
            }
        }

        AgyCommands::Login {
            alias,
            restart,
            no_refresh,
        } => {
            app.validate_login_alias(alias.as_deref())?;
            let result = match run_agy_headless_login(scratch_root, opts)? {
                HeadlessLoginResult::NoBrowser => {
                    println!(
                        "No local browser detected — switching to terminal authorization code flow:"
                    );
                    run_agy_terminal_code_login(scratch_root)?
                }
                other => other,
            };

            match result {
                HeadlessLoginResult::Completed {
                    credential_raw,
                    plan_tier,
                } => {
                    let spinner = (!no_refresh)
                        .then(|| Spinner::start("Saving Antigravity account and fetching quota..."));
                    let outcome = app.complete_isolated_login(
                        &credential_raw,
                        plan_tier,
                        alias.as_deref(),
                        restart,
                        !no_refresh,
                        Utc::now(),
                    )?;
                    drop(spinner);
                    print_login_outcome("agy", outcome);
                }
                HeadlessLoginResult::Cancelled | HeadlessLoginResult::NoBrowser => {
                    println!("Antigravity login cancelled. Your active session was not modified.");
                }
                HeadlessLoginResult::FallbackInteractive => {
                    let prep = app.prepare_login(alias.as_deref(), now)?;
                    if let Some(em) = &prep.auto_saved_email {
                        println!("Auto-saved current active Antigravity account ({em}) before login.");
                    }
                    if prep.desktop_running {
                        eprintln!(
                            "Note: Antigravity Desktop is running; it may refresh the previous account in the background unless closed (pass --restart to apply after login)."
                        );
                    }
                    println!(
                        "Opening 'agy' for sign-in. Complete login in your browser, then exit agy (/exit or Ctrl+D) to save."
                    );
                    let _ctrl_c = CtrlCGuard::new();
                    if let Err(err) = run_interactive_cmd("agy", &[], "Antigravity CLI") {
                        let _ = app.restore_login(&prep);
                        return Err(err);
                    }
                    let spinner = (!no_refresh)
                        .then(|| Spinner::start("Finalizing login and fetching quota..."));
                    let outcome =
                        app.finish_login(prep, alias.as_deref(), restart, !no_refresh, Utc::now())?;
                    drop(spinner);
                    drop(_ctrl_c);
                    print_login_outcome("agy", outcome);
                }
            }
        }

        AgyCommands::Switch {
            query,
            restart,
            refresh,
            json,
        } => {
            let selected = match query {
                Some(q) => q,
                None => {
                    let state = app.list_state(ListRefreshMode::Cached, false, now)?;
                    match pick_single_account(
                        "Select Antigravity account",
                        &state.accounts,
                        state.active_id.as_deref(),
                        "agent-auth agy switch <query>",
                    )? {
                        Some(q) => q,
                        None => return Ok(()),
                    }
                }
            };
            let res = app.switch_to(&selected, restart, refresh, now)?;
            print_switch_result("agy", &res, json)?;
        }

        AgyCommands::Next {
            restart,
            refresh,
            json,
        } => {
            let res = app.switch_next(restart, refresh, now)?;
            print_switch_result("agy", &res, json)?;
        }

        AgyCommands::Refresh {
            query,
            all,
            force,
            json,
        } => {
            let spinner = (!json).then(|| Spinner::start("Refreshing Antigravity quotas..."));
            let summary = app.refresh(query.as_deref(), all, force, now)?;
            drop(spinner);
            if json {
                print_json(&summary)?;
            } else {
                if !summary.refreshed_emails.is_empty() {
                    println!(
                        "Refreshed Antigravity quota for {} account(s): {}",
                        summary.refreshed_emails.len(),
                        summary.refreshed_emails.join(", ")
                    );
                }
                for w in summary.warnings {
                    eprintln!("Warning: {w}");
                }
            }
        }

        AgyCommands::Remove { queries, all, yes } => {
            let target_queries = if all {
                if !confirm_remove_all("Antigravity", yes)? {
                    println!("Cancelled.");
                    return Ok(());
                }
                Vec::new()
            } else if queries.is_empty() {
                let state = app.list_state(ListRefreshMode::Cached, false, now)?;
                match pick_multiple_accounts(
                    "Select Antigravity account(s) to remove (Space to toggle, Enter to confirm)",
                    &state.accounts,
                    state.active_id.as_deref(),
                    "agent-auth agy remove <query>...",
                )? {
                    Some(v) if !v.is_empty() => v,
                    _ => {
                        println!("No accounts selected.");
                        return Ok(());
                    }
                }
            } else {
                queries
            };
            let res = app.remove(&target_queries, all)?;
            println!(
                "Removed {} Antigravity account(s): {}",
                res.removed_emails.len(),
                res.removed_emails.join(", ")
            );
            if res.removed_was_active {
                println!("Note: Active Antigravity session was left intact (only removed from agent-auth).");
            }
        }

        AgyCommands::Alias { action } => match action {
            AliasAction::Set { query, alias } => {
                let acc = app.set_alias(&query, &alias)?;
                println!("Set agy alias '{}' for {}", acc.alias.as_deref().unwrap_or(""), acc.email);
            }
            AliasAction::Clear { query } => {
                let acc = app.clear_alias(&query)?;
                println!("Cleared agy alias for {}", acc.email);
            }
        },

        AgyCommands::Status { cached, json } => {
            let spinner = (!json && !cached)
                .then(|| Spinner::start("Checking Antigravity status..."));
            let report = app.status(cached, now)?;
            drop(spinner);
            if json {
                print_json(&report)?;
            } else {
                print_status_block("Antigravity Quota", "agy", &report, true, now, opts);
            }
        }

        AgyCommands::Import {
            path,
            from_t3,
            alias,
            no_refresh,
            json,
        } => {
            let spinner = (!json).then(|| {
                Spinner::start(if no_refresh {
                    "Importing Antigravity account(s)..."
                } else {
                    "Importing Antigravity account(s) & fetching quotas..."
                })
            });
            let report = app.import_path(
                path.as_deref(),
                from_t3,
                alias.as_deref(),
                !no_refresh,
                now,
            )?;
            drop(spinner);
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "Antigravity import complete: {} imported, {} updated, {} skipped.",
                    report.imported.len(),
                    report.updated.len(),
                    report.skipped.len()
                );
                for s in report.skipped {
                    eprintln!("Skipped: {s}");
                }
                for w in report.warnings {
                    eprintln!("Warning: {w}");
                }
            }
        }

        AgyCommands::Export { dir, json } => {
            let out_dir = dir.unwrap_or_else(|| PathBuf::from("agent-auth-export").join("agy"));
            let report = app.export_to_dir(&out_dir)?;
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "Exported {} Antigravity account(s) to {}",
                    report.count,
                    report.dir.display()
                );
                eprintln!(
                    "Security note: exported files contain plaintext OAuth tokens (mode 0600 on Unix). Store securely or delete after backup."
                );
            }
        }
    }
    Ok(())
}

fn handle_codex(
    command: CodexCommands,
    app: &CodexApp<'_, agent_auth::secret::PlatformSecretStore, UreqCodexApi>,
    scratch_root: &Path,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> Result<(), String> {
    match command {
        CodexCommands::List {
            active,
            refresh,
            refresh_all,
            cached,
            local,
            json,
        } => {
            let mut bg_triggered = false;
            let state = if !cached && !local && !refresh && !refresh_all && !json {
                let cached_state = app.list_state(CodexRefreshMode::Cached, now)?;
                if !cached_state.accounts.is_empty() && !has_cached_quota(&cached_state.accounts) {
                    let spinner = Spinner::start("Checking Codex quotas...");
                    let fresh = app.list_state(CodexRefreshMode::AutoStale60s, now)?;
                    drop(spinner);
                    fresh
                } else {
                    if has_stale_accounts(&cached_state.accounts, CODEX_STALE_SECS, now) {
                        spawn_bg_refresh("codex");
                        bg_triggered = true;
                    }
                    cached_state
                }
            } else {
                let mode = if cached {
                    CodexRefreshMode::Cached
                } else if local {
                    CodexRefreshMode::Local
                } else if refresh || refresh_all {
                    CodexRefreshMode::ForceAll
                } else {
                    CodexRefreshMode::AutoStale60s
                };
                let spinner = (!json && !cached && !local)
                    .then(|| Spinner::start("Checking Codex quotas..."));
                let fresh = app.list_state(mode, now)?;
                drop(spinner);
                fresh
            };
            if json {
                if active {
                    let filtered: Vec<&AccountRecord> = state
                        .accounts
                        .iter()
                        .filter(|a| state.active_id.as_deref() == Some(a.id.as_str()))
                        .collect();
                    print_json(&serde_json::json!({
                        "active_id": state.active_id,
                        "unsaved_active_email": state.unsaved_active_email,
                        "accounts": filtered,
                        "warnings": state.warnings,
                    }))?;
                } else {
                    print_json(&state)?;
                }
                return Ok(());
            }
            for w in &state.warnings {
                eprintln!("Warning: {w}");
            }
            if active {
                if let Some((idx, acc)) = state
                    .accounts
                    .iter()
                    .enumerate()
                    .find(|(_, a)| state.active_id.as_deref() == Some(a.id.as_str()))
                {
                    print!("{}", render_account_card(idx + 1, acc, true, now, opts));
                } else if let Some(email) = state.unsaved_active_email {
                    println!("Active Codex session ({email}) is not saved yet. Run 'agent-auth codex save'.");
                } else {
                    println!("No active Codex session found.");
                }
            } else {
                print!(
                    "{}",
                    render_provider_list(
                        &ProviderListView {
                            provider_title: "Codex Quota",
                            provider_cmd: "codex",
                            accounts: &state.accounts,
                            active_id: state.active_id.as_deref(),
                            unsaved_active_email: state.unsaved_active_email.as_deref(),
                            show_tip: true,
                        },
                        now,
                        opts,
                    )
                );
            }
            if bg_triggered {
                print_bg_refresh_note(opts);
            }
        }

        CodexCommands::Save {
            alias,
            no_refresh,
            json,
        } => {
            let spinner = (!json && !no_refresh)
                .then(|| Spinner::start("Saving Codex account and fetching quota..."));
            let res = app.save_current(alias.as_deref(), !no_refresh, now)?;
            drop(spinner);
            if json {
                print_json(&res)?;
            } else {
                let verb = if res.updated_existing { "Updated" } else { "Saved" };
                let al = res
                    .account
                    .alias
                    .as_deref()
                    .map(|a| format!(" (alias: {a})"))
                    .unwrap_or_default();
                println!("{verb} codex row {:02}: {}{al}", res.row_number, res.account.email);
                if let Some(w) = res.quota_warning {
                    eprintln!("Note: could not fetch quota ({w})");
                }
            }
        }

        CodexCommands::Login {
            alias,
            device_auth,
            no_refresh,
        } => {
            app.validate_login_alias(alias.as_deref())?;
            match run_codex_headless_login(scratch_root, device_auth, opts)? {
                HeadlessLoginResult::Completed { credential_raw, .. } => {
                    let spinner = (!no_refresh)
                        .then(|| Spinner::start("Saving Codex account and fetching quota..."));
                    let outcome = app.complete_isolated_login(
                        &credential_raw,
                        alias.as_deref(),
                        !no_refresh,
                        Utc::now(),
                    )?;
                    drop(spinner);
                    print_login_outcome("codex", outcome);
                }
                HeadlessLoginResult::Cancelled
                | HeadlessLoginResult::FallbackInteractive
                | HeadlessLoginResult::NoBrowser => {
                    println!("Codex login cancelled. Your active session was not modified.");
                }
            }
        }

        CodexCommands::Switch {
            query,
            refresh,
            json,
        } => {
            let selected = match query {
                Some(q) => q,
                None => {
                    let state = app.list_state(CodexRefreshMode::Cached, now)?;
                    match pick_single_account(
                        "Select Codex account",
                        &state.accounts,
                        state.active_id.as_deref(),
                        "agent-auth codex switch <query>",
                    )? {
                        Some(q) => q,
                        None => return Ok(()),
                    }
                }
            };
            let res = app.switch_to(&selected, refresh, now)?;
            print_switch_result("codex", &res, json)?;
        }

        CodexCommands::Next { refresh, json } => {
            let res = app.switch_next(refresh, now)?;
            print_switch_result("codex", &res, json)?;
        }

        CodexCommands::Refresh {
            query,
            all,
            local,
            json,
        } => {
            let spinner = (!json).then(|| Spinner::start("Refreshing Codex quotas..."));
            let summary = app.refresh(query.as_deref(), all, local, now)?;
            drop(spinner);
            if json {
                print_json(&summary)?;
            } else {
                if !summary.refreshed_emails.is_empty() {
                    println!(
                        "Refreshed Codex quota for {} account(s): {}",
                        summary.refreshed_emails.len(),
                        summary.refreshed_emails.join(", ")
                    );
                }
                for w in summary.warnings {
                    eprintln!("Warning: {w}");
                }
            }
        }

        CodexCommands::Remove { queries, all, yes } => {
            let target_queries = if all {
                if !confirm_remove_all("Codex", yes)? {
                    println!("Cancelled.");
                    return Ok(());
                }
                Vec::new()
            } else if queries.is_empty() {
                let state = app.list_state(CodexRefreshMode::Cached, now)?;
                match pick_multiple_accounts(
                    "Select Codex account(s) to remove (Space to toggle, Enter to confirm)",
                    &state.accounts,
                    state.active_id.as_deref(),
                    "agent-auth codex remove <query>...",
                )? {
                    Some(v) if !v.is_empty() => v,
                    _ => {
                        println!("No accounts selected.");
                        return Ok(());
                    }
                }
            } else {
                queries
            };
            let res = app.remove(&target_queries, all)?;
            println!(
                "Removed {} Codex account(s): {}",
                res.removed_emails.len(),
                res.removed_emails.join(", ")
            );
            if res.removed_was_active {
                println!("Note: Active ~/.codex/auth.json was left intact (only removed from agent-auth).");
            }
        }

        CodexCommands::Alias { action } => match action {
            AliasAction::Set { query, alias } => {
                let acc = app.set_alias(&query, &alias)?;
                println!("Set codex alias '{}' for {}", acc.alias.as_deref().unwrap_or(""), acc.email);
            }
            AliasAction::Clear { query } => {
                let acc = app.clear_alias(&query)?;
                println!("Cleared codex alias for {}", acc.email);
            }
        },

        CodexCommands::Status {
            cached,
            local,
            json,
        } => {
            let spinner = (!json && !cached && !local)
                .then(|| Spinner::start("Checking Codex status..."));
            let report = app.status(cached, local, now)?;
            drop(spinner);
            if json {
                print_json(&report)?;
            } else {
                print_status_block("Codex Quota", "codex", &report, false, now, opts);
            }
        }

        CodexCommands::Import {
            path,
            from_t3,
            alias,
            no_refresh,
            json,
        } => {
            let spinner = (!json && !no_refresh)
                .then(|| Spinner::start("Importing Codex account(s)..."));
            let report = if from_t3 {
                app.import_from_t3(path.as_deref(), !no_refresh, now)?
            } else {
                app.import_path(path.as_deref(), alias.as_deref(), !no_refresh, now)?
            };
            drop(spinner);
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "Codex import complete: {} imported, {} updated, {} skipped.",
                    report.imported.len(),
                    report.updated.len(),
                    report.skipped.len()
                );
                for s in report.skipped {
                    eprintln!("Skipped: {s}");
                }
                for w in report.warnings {
                    eprintln!("Warning: {w}");
                }
            }
        }

        CodexCommands::Export { dir, json } => {
            let out_dir = dir.unwrap_or_else(|| PathBuf::from("agent-auth-export").join("codex"));
            let report = app.export_to_dir(&out_dir)?;
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "Exported {} Codex account(s) to {}",
                    report.count,
                    report.dir.display()
                );
                eprintln!(
                    "Security note: exported *.auth.json files contain plaintext OAuth tokens (mode 0600 on Unix). Store securely or delete after backup."
                );
            }
        }

        CodexCommands::Reset {
            query,
            credit,
            json,
        } => {
            let spinner = (!json).then(|| Spinner::start("Redeeming Codex reset credit..."));
            let res = app.reset_credit(&query, credit.as_deref(), now)?;
            drop(spinner);
            if json {
                print_json(&res)?;
            } else {
                let status_text = match res.outcome {
                    agent_auth::codex::ConsumeOutcome::AlreadyRedeemed => "already redeemed",
                    _ => "reset credit redeemed",
                };
                let rem = res.remaining_credits.unwrap_or(0);
                let next_exp = res
                    .next_expires_at
                    .map(|dt| {
                        let local: DateTime<Local> = dt.with_timezone(&Local);
                        format!(" · next expires {}", local.format("%b %d"))
                    })
                    .unwrap_or_default();
                let rem_text = if rem == 0 {
                    "none left".to_owned()
                } else {
                    format!("{rem} left{next_exp}")
                };
                println!("{} ({status_text}) · {rem_text}", res.account.email);
            }
        }
    }
    Ok(())
}

fn print_login_outcome(provider: &str, outcome: LoginOutcome) {
    match outcome {
        LoginOutcome::Added {
            account,
            row_number,
            updated_existing,
            notes,
            ..
        } => {
            let verb = if updated_existing { "Updated" } else { "Added" };
            let al = account
                .alias
                .as_deref()
                .map(|a| format!(" (alias: {a})"))
                .unwrap_or_default();
            println!("{verb} {provider} row {:02}: {}{al}", row_number, account.email);
            for n in notes {
                println!("{n}");
            }
        }
        LoginOutcome::RestoredPrevious { email } => {
            let who = email.as_deref().unwrap_or("previous account");
            println!("Login cancelled. Restored previous active {provider} session ({who}).");
        }
        LoginOutcome::CancelledNoPrevious => {
            println!("Login cancelled. No active {provider} session was modified.");
        }
        LoginOutcome::UnchangedAccount { email } => {
            eprintln!(
                "Warning: Active {provider} session still belongs to '{email}' with the same refresh token (no new account added; existing alias preserved)."
            );
        }
    }
}

fn print_switch_result(
    provider: &str,
    res: &agent_auth::app::SwitchResult,
    json: bool,
) -> Result<(), String> {
    if json {
        print_json(res)?;
    } else {
        let al = res
            .account
            .alias
            .as_deref()
            .map(|a| format!(" ({a})"))
            .unwrap_or_default();
        if res.already_active {
            println!(
                "Already active ({provider}): row {:02} {}{al}",
                res.row_number, res.account.email
            );
        } else {
            println!(
                "Switched {provider} to row {:02}: {}{al}",
                res.row_number, res.account.email
            );
        }
        for n in &res.notes {
            println!("{n}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("Error: {msg}");
            ExitCode::FAILURE
        }
    }
}
