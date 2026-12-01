use agent_auth::app::{App, ListRefreshMode, LoginOutcome};
use agent_auth::cli::{AliasAction, Cli, Commands};
use agent_auth::desktop::PlatformDesktopControl;
use agent_auth::quota::{AgyPtyProber, write_capture_atomic};
use agent_auth::render::{RenderOptions, render_account_card, render_account_list, render_picker_item};
use agent_auth::secret::platform_secret_store;
use agent_auth::store::{AccountRecord, ConfigPaths};
use chrono::Utc;
use clap::{CommandFactory, Parser};
use dialoguer::{Confirm, MultiSelect, Select};
use std::io::{self, IsTerminal, Read};
use std::process::{Command, ExitCode};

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
    // CTRL_C_EVENT == 0; returning 1 consumes Ctrl+C in parent without affecting child inheritance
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

fn run_interactive_agy() -> Result<(), String> {
    let mut cmd = Command::new("agy");
    cmd.stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());

    // Restore default SIGINT in child on Unix so Ctrl+C interrupts `agy` normally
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
        .map_err(|e| format!("Failed to launch 'agy' (is Antigravity CLI installed in PATH?): {e}"))?;
    let _ = child.wait();
    Ok(())
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), String> {
    let s = serde_json::to_string_pretty(val)
        .map_err(|e| format!("Failed to serialize JSON output: {e}"))?;
    println!("{s}");
    Ok(())
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();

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
        clap_complete::generate(shell, &mut cmd, "agy-auth", &mut io::stdout());
        return Ok(());
    }

    let paths = ConfigPaths::from_env()?;
    let secrets = platform_secret_store();
    let desktop = PlatformDesktopControl::new(paths.desktop_singleton_lock.clone());
    let prober = AgyPtyProber::default();
    let app = App::new(paths, &secrets, &desktop, &prober);
    let now = Utc::now();
    let opts = render_opts();

    match cli.command {
        Commands::List {
            active,
            refresh,
            refresh_all,
            cached,
            force,
            json,
        } => {
            let mode = if cached {
                ListRefreshMode::Cached
            } else if refresh_all {
                ListRefreshMode::RefreshAll
            } else if refresh {
                ListRefreshMode::RefreshActive
            } else {
                ListRefreshMode::AutoStale60s
            };
            if !json && mode != ListRefreshMode::Cached && io::stderr().is_terminal() {
                eprint!("Checking Antigravity quota...\r");
            }
            let state = app.list_state(mode, force, now)?;
            if !json && mode != ListRefreshMode::Cached && io::stderr().is_terminal() {
                eprint!("                             \r");
            }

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
                    println!("Active session ({email}) is not saved yet. Run 'agy-auth save' to add it.");
                } else {
                    println!("No active Antigravity session found.");
                }
            } else {
                print!(
                    "{}",
                    render_account_list(
                        &state.accounts,
                        state.active_id.as_deref(),
                        state.unsaved_active_email.as_deref(),
                        now,
                        opts,
                    )
                );
            }
        }

        Commands::Save {
            alias,
            no_refresh,
            json,
        } => {
            if !json && !no_refresh && io::stderr().is_terminal() {
                eprint!("Saving account and fetching quota...\r");
            }
            let res = app.save_current(alias.as_deref(), !no_refresh, now)?;
            if !json && !no_refresh && io::stderr().is_terminal() {
                eprint!("                                    \r");
            }
            if json {
                print_json(&res)?;
            } else {
                let verb = if res.updated_existing { "Updated" } else { "Saved" };
                let alias_part = res
                    .account
                    .alias
                    .as_deref()
                    .map(|a| format!(" (alias: {a})"))
                    .unwrap_or_default();
                println!(
                    "{verb} row {:02}: {}{alias_part}",
                    res.row_number, res.account.email
                );
                if let Some(w) = res.quota_warning {
                    eprintln!("Note: could not fetch quota ({w})");
                }
            }
        }

        Commands::Login {
            alias,
            restart,
            no_refresh,
        } => {
            let prep = app.prepare_login(alias.as_deref(), now)?;
            if let Some(em) = &prep.auto_saved_email {
                println!("Auto-saved current active account ({em}) before login.");
            }
            if prep.desktop_running {
                eprintln!(
                    "Note: Antigravity Desktop is running; it may refresh the previous account in the background unless closed (pass --restart to apply the new account after login)."
                );
            }
            println!(
                "Opening 'agy' for sign-in. Complete login in your browser, then exit agy (/exit or Ctrl+D) to save."
            );
            // Keep Ctrl+C guard across BOTH `agy` execution and `finish_login` rollback/save
            let _ctrl_c_guard = CtrlCGuard::new();
            run_interactive_agy()?;

            if !no_refresh && io::stderr().is_terminal() {
                eprint!("Finalizing login and fetching quota...\r");
            }
            let outcome = app.finish_login(prep, alias.as_deref(), restart, !no_refresh, Utc::now())?;
            drop(_ctrl_c_guard);
            if !no_refresh && io::stderr().is_terminal() {
                eprint!("                                      \r");
            }

            match outcome {
                LoginOutcome::Added {
                    account,
                    row_number,
                    updated_existing,
                    notes,
                    ..
                } => {
                    let verb = if updated_existing { "Updated" } else { "Added" };
                    let alias_part = account
                        .alias
                        .as_deref()
                        .map(|a| format!(" (alias: {a})"))
                        .unwrap_or_default();
                    println!("{verb} row {:02}: {}{alias_part}", row_number, account.email);
                    for n in notes {
                        println!("{n}");
                    }
                }
                LoginOutcome::RestoredPrevious { email } => {
                    let who = email.as_deref().unwrap_or("previous account");
                    println!("Login cancelled. Restored previous active session ({who}).");
                }
                LoginOutcome::CancelledNoPrevious => {
                    println!("Login cancelled. No active session was modified.");
                }
                LoginOutcome::UnchangedAccount { email } => {
                    eprintln!(
                        "Warning: Active session still belongs to '{email}' with the same refresh token (no new account added; existing alias preserved)."
                    );
                }
            }
        }

        Commands::Switch {
            query,
            restart,
            refresh,
            json,
        } => {
            let selected_query = match query {
                Some(q) => q,
                None => {
                    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                        return Err(
                            "Missing account selector in non-interactive mode. Usage: agy-auth switch <query>".into(),
                        );
                    }
                    let state = app.list_state(ListRefreshMode::Cached, false, now)?;
                    if state.accounts.is_empty() {
                        return Err(
                            "No saved accounts. Run 'agy-auth save' or 'agy-auth login' first.".into(),
                        );
                    }
                    let items: Vec<String> = state
                        .accounts
                        .iter()
                        .enumerate()
                        .map(|(i, a)| {
                            let is_active = state.active_id.as_deref() == Some(a.id.as_str());
                            render_picker_item(i + 1, a, is_active)
                        })
                        .collect();
                    let default_idx = state
                        .active_id
                        .as_deref()
                        .and_then(|aid| state.accounts.iter().position(|a| a.id == aid))
                        .unwrap_or(0);
                    let chosen = Select::new()
                        .with_prompt("Select Antigravity account")
                        .items(&items)
                        .default(default_idx)
                        .interact_opt()
                        .map_err(|e| format!("Interactive selection failed: {e}"))?;
                    match chosen {
                        Some(idx) => (idx + 1).to_string(),
                        None => return Ok(()),
                    }
                }
            };

            let res = app.switch_to(&selected_query, restart, refresh, now)?;
            if json {
                print_json(&res)?;
            } else {
                let alias_part = res
                    .account
                    .alias
                    .as_deref()
                    .map(|a| format!(" ({a})"))
                    .unwrap_or_default();
                if res.already_active {
                    println!("Already active: row {:02} {}{alias_part}", res.row_number, res.account.email);
                } else {
                    println!("Switched to row {:02}: {}{alias_part}", res.row_number, res.account.email);
                }
                for n in res.notes {
                    println!("{n}");
                }
            }
        }

        Commands::Next {
            restart,
            refresh,
            json,
        } => {
            let res = app.switch_next(restart, refresh, now)?;
            if json {
                print_json(&res)?;
            } else {
                let alias_part = res
                    .account
                    .alias
                    .as_deref()
                    .map(|a| format!(" ({a})"))
                    .unwrap_or_default();
                if res.already_active {
                    println!("Only 1 saved account — staying on row {:02} {}{alias_part}", res.row_number, res.account.email);
                } else {
                    println!("Switched to row {:02}: {}{alias_part}", res.row_number, res.account.email);
                }
                for n in res.notes {
                    println!("{n}");
                }
            }
        }

        Commands::Refresh {
            query,
            all,
            force,
            json,
        } => {
            if !json && io::stderr().is_terminal() {
                eprint!("Refreshing Antigravity quota...\r");
            }
            let summary = app.refresh(query.as_deref(), all, force, now)?;
            if !json && io::stderr().is_terminal() {
                eprint!("                               \r");
            }
            if json {
                print_json(&summary)?;
            } else {
                if !summary.refreshed_emails.is_empty() {
                    println!(
                        "Refreshed quota for {} account(s): {}",
                        summary.refreshed_emails.len(),
                        summary.refreshed_emails.join(", ")
                    );
                }
                for w in summary.warnings {
                    eprintln!("Warning: {w}");
                }
            }
        }

        Commands::Remove { queries, all, yes } => {
            let target_queries = if all {
                if !yes {
                    if !io::stdin().is_terminal() {
                        return Err("Refusing 'remove --all' without --yes in non-interactive mode.".into());
                    }
                    let confirmed = Confirm::new()
                        .with_prompt("Remove ALL saved accounts from agy-auth?")
                        .default(false)
                        .interact()
                        .map_err(|e| format!("Confirmation failed: {e}"))?;
                    if !confirmed {
                        println!("Cancelled.");
                        return Ok(());
                    }
                }
                Vec::new()
            } else if queries.is_empty() {
                if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                    return Err(
                        "Missing account selector in non-interactive mode. Usage: agy-auth remove <query>...".into(),
                    );
                }
                let state = app.list_state(ListRefreshMode::Cached, false, now)?;
                if state.accounts.is_empty() {
                    return Err("No saved accounts to remove.".into());
                }
                let items: Vec<String> = state
                    .accounts
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        let is_active = state.active_id.as_deref() == Some(a.id.as_str());
                        render_picker_item(i + 1, a, is_active)
                    })
                    .collect();
                let chosen = MultiSelect::new()
                    .with_prompt("Select account(s) to remove (Space to toggle, Enter to confirm)")
                    .items(&items)
                    .interact_opt()
                    .map_err(|e| format!("Interactive selection failed: {e}"))?;
                let Some(idxs) = chosen else {
                    return Ok(());
                };
                if idxs.is_empty() {
                    println!("No accounts selected.");
                    return Ok(());
                }
                idxs.into_iter().map(|i| (i + 1).to_string()).collect()
            } else {
                queries
            };

            let res = app.remove(&target_queries, all)?;
            println!(
                "Removed {} account(s) from agy-auth: {}",
                res.removed_emails.len(),
                res.removed_emails.join(", ")
            );
            if res.removed_was_active {
                println!(
                    "Note: Your currently active Antigravity session was left intact (only removed from agy-auth)."
                );
            }
        }

        Commands::Alias { action } => match action {
            AliasAction::Set { query, alias } => {
                let acc = app.set_alias(&query, &alias)?;
                println!(
                    "Set alias '{}' for {}",
                    acc.alias.as_deref().unwrap_or(""),
                    acc.email
                );
            }
            AliasAction::Clear { query } => {
                let acc = app.clear_alias(&query)?;
                println!("Cleared alias for {}", acc.email);
            }
        },

        Commands::Status { cached, json } => {
            if !json && !cached && io::stderr().is_terminal() {
                eprint!("Checking active Antigravity status...\r");
            }
            let report = app.status(cached, now)?;
            if !json && !cached && io::stderr().is_terminal() {
                eprint!("                                     \r");
            }
            if json {
                print_json(&report)?;
            } else {
                for w in &report.warnings {
                    eprintln!("Warning: {w}");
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
                        println!("Active session is not saved in agy-auth yet (run 'agy-auth save').");
                        print!("{}", render_account_card(0, &temp_acc, true, now, opts));
                    }
                    (None, None) => {
                        println!("No active Antigravity session found.");
                    }
                }
                let desktop_state = if report.desktop_running { "running" } else { "not running" };
                let tok = report
                    .token_status
                    .map(|s| format!("{s:?}").to_lowercase())
                    .unwrap_or_else(|| "none".into());
                println!(
                    "Saved accounts: {} · Token: {} · Desktop: {}",
                    report.total_saved, tok, desktop_state
                );
            }
        }

        Commands::Completion { .. } | Commands::Capture { .. } => unreachable!(),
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
