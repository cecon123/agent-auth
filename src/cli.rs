use clap::{Parser, Subcommand};
use clap_complete::Shell;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "agent-auth",
    version,
    about = "Fast, secure multi-account switcher and quota viewer for Antigravity (agy) and OpenAI Codex (codex)"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Unified dashboard showing saved accounts & quota for both Antigravity and Codex
    #[command(visible_alias = "ls")]
    List {
        /// Show only active account(s)
        #[arg(long)]
        active: bool,
        /// Force-refresh active Antigravity account and all Codex accounts
        #[arg(long, conflicts_with_all = ["cached", "refresh_all"])]
        refresh: bool,
        /// Force-refresh all accounts across both providers
        #[arg(long, conflicts_with_all = ["cached", "refresh"])]
        refresh_all: bool,
        /// Show cached quota immediately with zero network/PTY calls
        #[arg(long, visible_alias = "no-refresh")]
        cached: bool,
        /// Use local Codex rollout files instead of ChatGPT usage API
        #[arg(long)]
        local: bool,
        /// Allow probing inactive Antigravity accounts even while Desktop is running
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Unified status of currently active Antigravity & Codex sessions
    Status {
        /// Show cached quota immediately without probing/API calls
        #[arg(long, conflicts_with = "local")]
        cached: bool,
        /// Use local Codex rollout files instead of ChatGPT usage API
        #[arg(long)]
        local: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Refresh quota across both Antigravity and Codex
    Refresh {
        /// Refresh all saved accounts (including inactive Antigravity accounts)
        #[arg(long)]
        all: bool,
        /// Use local Codex rollout files instead of ChatGPT usage API
        #[arg(long)]
        local: bool,
        /// Allow probing inactive Antigravity accounts even while Desktop is running
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Manage Antigravity (agy) accounts
    #[command(visible_alias = "a")]
    Agy {
        #[command(subcommand)]
        command: AgyCommands,
    },

    /// Manage OpenAI Codex (codex) accounts
    #[command(visible_alias = "c")]
    Codex {
        #[command(subcommand)]
        command: CodexCommands,
    },

    /// Import saved accounts from T3 Code (~/.t3/userdata) into agent-auth
    Import {
        /// Optional path to T3 Code userdata directory (defaults to ~/.t3/userdata or $T3_USERDATA)
        path: Option<PathBuf>,
        /// Import accounts from T3 Code (default when using top-level `agent-auth import`)
        #[arg(long)]
        from_t3: bool,
        /// Skip fetching live quota after import
        #[arg(long)]
        no_refresh: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Check for or install the latest release of agent-auth from GitHub Releases
    Update {
        /// Only check if a newer version is available without installing
        #[arg(long)]
        check: bool,
        /// Install a specific release tag (e.g. v0.2.0)
        #[arg(long)]
        version: Option<String>,
        /// Reinstall even if already on the latest version
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Print shell completion script to stdout
    Completion {
        /// Target shell
        shell: Shell,
    },

    /// Internal helper used by agy --settings statusLine to capture JSON atomically
    #[command(name = "_capture", hide = true)]
    Capture { output: PathBuf },

    /// Internal detached background quota refresh worker (Stale-While-Revalidate)
    #[command(name = "_bg-refresh", hide = true)]
    BgRefresh { target: String },
}

#[derive(Debug, Subcommand)]
pub enum AgyCommands {
    /// List saved Antigravity accounts with detailed quota cards
    #[command(visible_alias = "ls")]
    List {
        #[arg(long)]
        active: bool,
        #[arg(long, conflicts_with_all = ["cached", "refresh_all"])]
        refresh: bool,
        #[arg(long, conflicts_with_all = ["cached", "refresh"])]
        refresh_all: bool,
        #[arg(long, visible_alias = "no-refresh")]
        cached: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Save or update the currently active Antigravity session
    Save {
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        no_refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Sign in to a new Antigravity account via agy (rolls back on cancel)
    Login {
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        restart: bool,
        #[arg(long)]
        no_refresh: bool,
    },
    /// Switch active Antigravity account (interactive picker if selector omitted)
    #[command(visible_aliases = ["sw", "use"])]
    Switch {
        query: Option<String>,
        #[arg(long)]
        restart: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Rotate to the next saved Antigravity account (round-robin)
    Next {
        #[arg(long)]
        restart: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Refresh Antigravity quota via official agy probe
    Refresh {
        query: Option<String>,
        #[arg(long, conflicts_with = "query")]
        all: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove saved Antigravity account(s) from agent-auth
    #[command(visible_alias = "rm")]
    Remove {
        queries: Vec<String>,
        #[arg(long, conflicts_with = "queries")]
        all: bool,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Set or clear a friendly alias
    Alias {
        #[command(subcommand)]
        action: AliasAction,
    },
    /// Show active Antigravity account, quota, and Desktop status
    Status {
        #[arg(long)]
        cached: bool,
        #[arg(long)]
        json: bool,
    },
    /// Import Antigravity credential JSON file(s) or T3 Code profiles into the OS keyring
    Import {
        /// Path to credential file, export dir, or T3 Code userdata dir (defaults to ~/.t3/userdata)
        path: Option<PathBuf>,
        /// Import all Antigravity profiles from T3 Code (~/.t3/userdata)
        #[arg(long)]
        from_t3: bool,
        #[arg(long)]
        alias: Option<String>,
        /// Skip fetching live quota after import
        #[arg(long)]
        no_refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Export saved Antigravity profiles to a directory (plaintext, mode 0600)
    Export {
        dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CodexCommands {
    /// List saved Codex accounts with detailed 5h/Weekly quota and reset credits
    #[command(visible_alias = "ls")]
    List {
        #[arg(long)]
        active: bool,
        #[arg(long, conflicts_with_all = ["cached", "local"])]
        refresh: bool,
        #[arg(long, conflicts_with_all = ["cached", "local"])]
        refresh_all: bool,
        #[arg(long, visible_alias = "no-refresh")]
        cached: bool,
        /// Read local ~/.codex/sessions rollout files instead of calling ChatGPT usage API
        #[arg(long, visible_alias = "skip-api")]
        local: bool,
        #[arg(long)]
        json: bool,
    },
    /// Save or update the currently active ~/.codex/auth.json session
    Save {
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        no_refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Sign in to a new Codex account via `codex login` (rolls back on cancel)
    Login {
        #[arg(long)]
        alias: Option<String>,
        /// Pass --device-auth to `codex login`
        #[arg(long)]
        device_auth: bool,
        #[arg(long)]
        no_refresh: bool,
    },
    /// Switch active Codex account (interactive picker if selector omitted)
    #[command(visible_aliases = ["sw", "use"])]
    Switch {
        query: Option<String>,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Rotate to the next saved Codex account (round-robin)
    Next {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Refresh Codex quota via ChatGPT usage API (or --local rollout files)
    Refresh {
        query: Option<String>,
        #[arg(long, conflicts_with = "query")]
        all: bool,
        #[arg(long, visible_alias = "skip-api")]
        local: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove saved Codex account(s) from agent-auth
    #[command(visible_alias = "rm")]
    Remove {
        queries: Vec<String>,
        #[arg(long, conflicts_with = "queries")]
        all: bool,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Set or clear a friendly alias
    Alias {
        #[command(subcommand)]
        action: AliasAction,
    },
    /// Show active Codex session and quota
    Status {
        #[arg(long, conflicts_with = "local")]
        cached: bool,
        #[arg(long, visible_alias = "skip-api")]
        local: bool,
        #[arg(long)]
        json: bool,
    },
    /// Import Codex auth JSON file(s) into the OS keyring (defaults to ~/.codex/accounts/ with alias migration)
    Import {
        path: Option<PathBuf>,
        /// Import Codex profiles from T3 Code (~/.t3/userdata)
        #[arg(long)]
        from_t3: bool,
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        no_refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Export saved Codex accounts as standard *.auth.json files (plaintext, mode 0600)
    Export {
        dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Redeem the soonest-expiring (or named) rate-limit reset credit for a Codex account
    Reset {
        query: String,
        /// Specific reset credit ID to redeem instead of earliest-expiring
        #[arg(long)]
        credit: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AliasAction {
    /// Set or replace an account's alias
    Set { query: String, alias: String },
    /// Clear an account's alias
    Clear { query: String },
}

/// Multi-call binary support:
/// - Invoking via symlink `agy-auth` (or `agy-auth.exe`) scopes into `agent-auth agy ...`
/// - Invoking via symlink `codex-auth` (or `codex-auth.exe`) scopes into `agent-auth codex ...`
pub fn normalize_multicall_args<I, S>(args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut vec: Vec<String> = args.into_iter().map(Into::into).collect();
    let Some(argv0) = vec.first() else {
        return vec;
    };
    let file_name = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name)
        .to_lowercase();

    let provider = match stem.as_str() {
        "agy-auth" => "agy",
        "codex-auth" => "codex",
        _ => return vec,
    };

    let first_arg = vec.get(1).map(String::as_str);
    if matches!(
        first_arg,
        Some(
            "-V" | "--version"
                | "completion"
                | "update"
                | "_capture"
                | "_bg-refresh"
                | "agy"
                | "codex"
        )
    ) {
        return vec;
    }

    vec.insert(1, provider.to_owned());
    vec
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_parses_unified_and_provider_subcommands() {
        let c = Cli::try_parse_from(["agent-auth", "ls", "--cached"]).unwrap();
        assert!(matches!(c.command, Commands::List { cached: true, .. }));

        let c = Cli::try_parse_from(["agent-auth", "agy", "sw", "02", "--restart"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::Agy {
                command: AgyCommands::Switch {
                    query: Some(_),
                    restart: true,
                    ..
                }
            }
        ));

        let c = Cli::try_parse_from(["agent-auth", "codex", "login", "--device-auth"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::Codex {
                command: CodexCommands::Login {
                    device_auth: true,
                    ..
                }
            }
        ));

        let c = Cli::try_parse_from([
            "agent-auth",
            "codex",
            "reset",
            "work",
            "--credit",
            "cred-1",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            c.command,
            Commands::Codex {
                command: CodexCommands::Reset {
                    credit: Some(_),
                    json: true,
                    ..
                }
            }
        ));

        let c = Cli::try_parse_from(["agent-auth", "codex", "import"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::Codex {
                command: CodexCommands::Import { path: None, .. }
            }
        ));

        let c = Cli::try_parse_from(["agent-auth", "_capture", "/tmp/out.json"]).unwrap();
        assert!(matches!(c.command, Commands::Capture { .. }));
    }

    #[test]
    fn test_multicall_symlink_normalization() {
        let a = normalize_multicall_args(["/usr/local/bin/agy-auth", "next", "--restart"]);
        assert_eq!(a, vec!["/usr/local/bin/agy-auth", "agy", "next", "--restart"]);

        let c = normalize_multicall_args([r"C:\bin\codex-auth.exe", "switch", "02"]);
        assert_eq!(c, vec![r"C:\bin\codex-auth.exe", "codex", "switch", "02"]);

        let c_help = normalize_multicall_args(["codex-auth", "--help"]);
        assert_eq!(c_help, vec!["codex-auth", "codex", "--help"]);

        let c_bg = normalize_multicall_args([r"C:\bin\codex-auth.exe", "_bg-refresh", "codex"]);
        assert_eq!(c_bg, vec![r"C:\bin\codex-auth.exe", "_bg-refresh", "codex"]);

        let a_bg = normalize_multicall_args(["agy-auth", "_bg-refresh", "agy"]);
        assert_eq!(a_bg, vec!["agy-auth", "_bg-refresh", "agy"]);

        let main = normalize_multicall_args(["agent-auth", "list"]);
        assert_eq!(main, vec!["agent-auth", "list"]);
    }
}
