use clap::{Parser, Subcommand};
use clap_complete::Shell;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "agy-auth",
    version,
    about = "Fast, secure multi-account switcher and quota viewer for Antigravity CLI & Desktop"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List saved accounts with detailed model quota cards
    #[command(visible_alias = "ls")]
    List {
        /// Show only the currently active account
        #[arg(long)]
        active: bool,
        /// Force-refresh quota for the active account
        #[arg(long, conflicts_with_all = ["cached", "refresh_all"])]
        refresh: bool,
        /// Refresh quota for all saved accounts
        #[arg(long, conflicts_with_all = ["cached", "refresh"])]
        refresh_all: bool,
        /// Show cached quota immediately without probing agy
        #[arg(long, visible_alias = "no-refresh")]
        cached: bool,
        /// Allow probing inactive accounts even while Antigravity Desktop is running
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Capture/update the currently active Antigravity session without logging out
    Save {
        /// Optional short friendly alias (e.g. personal, work)
        #[arg(long)]
        alias: Option<String>,
        /// Skip initial quota probe after saving
        #[arg(long)]
        no_refresh: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Sign in to a new account via agy and save it (preserves & restores current session on cancel)
    Login {
        /// Optional short friendly alias for the newly signed-in account
        #[arg(long)]
        alias: Option<String>,
        /// Restart Antigravity Desktop (if running) after login completes
        #[arg(long)]
        restart: bool,
        /// Skip initial quota probe after login
        #[arg(long)]
        no_refresh: bool,
    },

    /// Switch the active Antigravity account (interactive picker if selector omitted)
    #[command(visible_aliases = ["sw", "use"])]
    Switch {
        /// Row number (1/01), alias, or email (substring allowed)
        query: Option<String>,
        /// Restart Antigravity Desktop if currently running
        #[arg(long)]
        restart: bool,
        /// Refresh quota immediately after switching
        #[arg(long)]
        refresh: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Rotate to the next saved account (round-robin)
    Next {
        /// Restart Antigravity Desktop if currently running
        #[arg(long)]
        restart: bool,
        /// Refresh quota immediately after switching
        #[arg(long)]
        refresh: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Refresh cached quota and plan tier via official agy statusLine probe
    Refresh {
        /// Optional account selector (row number, alias, or email); defaults to active account
        query: Option<String>,
        /// Refresh all saved accounts
        #[arg(long, conflicts_with = "query")]
        all: bool,
        /// Allow probing inactive accounts even while Antigravity Desktop is running
        #[arg(long)]
        force: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Remove one or more accounts from agy-auth (does not log out active tools)
    #[command(visible_alias = "rm")]
    Remove {
        /// Account selector(s) to remove; interactive picker if omitted
        queries: Vec<String>,
        /// Remove all saved accounts
        #[arg(long, conflicts_with = "queries")]
        all: bool,
        /// Skip confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Manage short friendly aliases for saved accounts
    Alias {
        #[command(subcommand)]
        action: AliasAction,
    },

    /// Show current active session, quota summary, and Desktop status
    Status {
        /// Show cached quota immediately without probing agy
        #[arg(long)]
        cached: bool,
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
}

#[derive(Debug, Subcommand)]
pub enum AliasAction {
    /// Set or replace an account's alias
    Set { query: String, alias: String },
    /// Clear an account's alias
    Clear { query: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_parses_all_subcommands_and_aliases() {
        let c = Cli::try_parse_from(["agy-auth", "ls", "--refresh-all", "--force"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::List {
                refresh_all: true,
                force: true,
                ..
            }
        ));

        let c = Cli::try_parse_from(["agy-auth", "sw", "02", "--restart", "--json"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::Switch {
                query: Some(_),
                restart: true,
                json: true,
                ..
            }
        ));

        let c = Cli::try_parse_from(["agy-auth", "use"]).unwrap();
        assert!(matches!(c.command, Commands::Switch { query: None, .. }));

        let c = Cli::try_parse_from(["agy-auth", "next", "--restart"]).unwrap();
        assert!(matches!(c.command, Commands::Next { restart: true, .. }));

        let c = Cli::try_parse_from(["agy-auth", "rm", "01", "work"]).unwrap();
        assert!(matches!(c.command, Commands::Remove { .. }));

        let c = Cli::try_parse_from(["agy-auth", "alias", "set", "1", "work"]).unwrap();
        assert!(matches!(
            c.command,
            Commands::Alias {
                action: AliasAction::Set { .. }
            }
        ));

        let c = Cli::try_parse_from(["agy-auth", "completion", "bash"]).unwrap();
        assert!(matches!(c.command, Commands::Completion { .. }));

        let c = Cli::try_parse_from(["agy-auth", "_capture", "/tmp/out.json"]).unwrap();
        assert!(matches!(c.command, Commands::Capture { .. }));
    }
}
