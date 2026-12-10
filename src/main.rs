//! tincan — local, daemonless message bus between agent sessions (Claude Code, Codex, Grok).
//! Store: <team>/.tincan/tincan.db (SQLite WAL), holding only mail still in flight.
//! Every command prints one JSON object.

mod commands;
mod error;
mod harness;
mod hooks;
mod identity;
mod store;
mod update;
mod wake;

use clap::{Parser, Subcommand};
use error::{Code, TincanError};

#[derive(Parser)]
#[command(
    name = "tincan",
    version,
    about = "Message other agent sessions on the same team floor"
)]
pub struct Cli {
    /// Team directory (else TINCAN_TEAM_DIR, else nearest ancestor with .tincan/)
    #[arg(long, global = true)]
    pub team_dir: Option<String>,
    /// Act as this role (else TINCAN_ROLE, else inferred from the harness session)
    #[arg(long = "as", global = true)]
    pub as_role: Option<String>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Create .tincan/ in the team dir
    Init,
    /// Claim a role for this session
    Register {
        role: String,
        #[arg(long)]
        harness: Option<String>,
        /// Owner PID to bind liveness to; 0 = heartbeat only (one-shot harnesses)
        #[arg(long)]
        pid: Option<i64>,
        /// How senders wake this session when idle: none (default; hooks/wait), auto,
        /// tmux:PANE, cmux:SURFACE, or cmd:SHELL
        #[arg(long)]
        wake: Option<String>,
    },
    /// Release this session's role
    Unregister,
    /// Show the resolved role and unread count
    Whoami,
    /// List peers (active only unless --all)
    Peers {
        #[arg(long)]
        all: bool,
    },
    /// Send a DM (`<role>`) or broadcast (`'*'`); body `-` reads stdin. A DM to a harness name
    /// (claude, codex, grok) with no session running starts one that answers and exits,
    /// or with --stay keeps taking follow-ups until you're done
    Send {
        to: String,
        body: String,
        /// Idempotency key: resending with the same key returns the original message
        #[arg(long)]
        client_id: Option<String>,
        #[arg(long)]
        reply_to: Option<String>,
        /// FYI only: replies to this message are rejected
        #[arg(long)]
        no_reply: bool,
        /// Fail instead of starting a headless session when the recipient isn't running
        #[arg(long, conflicts_with = "new")]
        no_launch: bool,
        /// A started session stays for follow-ups, and can ask you questions, until you tell
        /// it it's done or your session ends
        #[arg(long)]
        stay: bool,
        /// Start a fresh session (next free name, e.g. claude-2) even if one is running
        #[arg(long)]
        new: bool,
    },
    /// Reply to a message; the original sender is resolved from `<id>`
    Reply {
        id: String,
        /// Reply body; `-` reads stdin
        body: String,
    },
    /// Read unread messages
    Inbox {
        /// Show without leasing or marking read
        #[arg(long)]
        peek: bool,
        /// Print the unread count only
        #[arg(long)]
        count: bool,
        /// Lease messages and leave them unread until `tincan ack`
        #[arg(long)]
        require_ack: bool,
        /// Maximum messages returned in one call
        #[arg(long, default_value_t = 25, value_parser = inbox_limit)]
        limit: usize,
        /// Continue a non-consuming peek from a previous `next_cursor`
        #[arg(long, requires = "peek", conflicts_with = "count")]
        after: Option<String>,
    },
    /// Mark leased messages read
    Ack { ids: Vec<String> },
    /// Block until a message is available or the timeout passes
    Wait {
        #[arg(long, default_value_t = 300.0, value_parser = seconds)]
        timeout: f64,
        /// Wait until every recipient of this message has replied (fan-out gather)
        #[arg(long)]
        replies_to: Option<String>,
    },
    /// Harness hook entry point (event also read from stdin); never fails the turn
    Hook {
        #[arg(long, default_value = "UserPromptSubmit")]
        event: String,
        /// Stop only: wait up to this many seconds for replies to this session's open requests
        #[arg(long, default_value_t = 0.0, value_parser = seconds)]
        linger: f64,
    },
    /// List loaded harness profiles and wake drivers, with any config errors
    Extensions,
    /// Print the hook config for a harness (merge it into the file it names)
    Hooks {
        #[arg(long)]
        harness: String,
    },
    /// Install the tincan skill for Claude Code, Codex and Grok (the installers run this)
    InstallSkills,
    /// Update this binary to the latest release (checksum-verified). Set "updates" in
    /// ~/.config/tincan/config.json (or TINCAN_UPDATES) to notify (default), auto or off
    SelfUpdate {
        /// Only report whether a newer release exists
        #[arg(long)]
        check: bool,
        #[arg(long, hide = true, conflicts_with = "check")]
        background: bool,
    },
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e)
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            e.exit()
        }
        Err(e) => fail(TincanError::new(
            Code::Usage,
            e.to_string().trim().to_string(),
        )),
    };
    match commands::run(cli) {
        Ok(Some(v)) => println!("{}", with_setup(v)),
        Ok(None) => {}
        Err(e) => fail(e),
    }
}

/// Anything tincan set up on its own (a team, a registration) is confirmed in the output.
fn with_setup(v: serde_json::Value) -> serde_json::Value {
    store::attach_notes(v)
}

fn fail(e: TincanError) -> ! {
    println!("{}", with_setup(e.to_json()));
    std::process::exit(e.code.exit());
}

/// Durations must be finite and non-negative: a NaN deadline would never pass.
fn seconds(s: &str) -> std::result::Result<f64, String> {
    match s.parse::<f64>() {
        Ok(v) if v.is_finite() && v >= 0.0 => Ok(v),
        _ => Err(format!("{s:?} is not a non-negative number of seconds")),
    }
}

fn inbox_limit(s: &str) -> std::result::Result<usize, String> {
    match s.parse::<usize>() {
        Ok(value @ 1..=100) => Ok(value),
        _ => Err(format!("{s:?} is not an integer from 1 through 100")),
    }
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_help_matches_current_contracts() {
        let cmd = Cli::command();
        cmd.clone().debug_assert();

        for sub in cmd.get_subcommands() {
            if !sub.is_hide_set() {
                assert!(
                    sub.get_about().is_some(),
                    "subcommand {:?} must have help text",
                    sub.get_name()
                );
            }
        }

        let inbox = cmd
            .find_subcommand("inbox")
            .expect("inbox subcommand exists");
        let after = inbox
            .get_arguments()
            .find(|a| a.get_id() == "after")
            .expect("inbox --after exists");
        let help = after
            .get_help()
            .map(ToString::to_string)
            .unwrap_or_default()
            .to_lowercase();
        assert!(
            help.contains("cursor") && !help.contains("message id"),
            "inbox --after help must describe next_cursor, not message id: {help:?}"
        );
    }

    #[test]
    fn readme_does_not_claim_launched_sessions_start_in_team_dir() {
        let readme = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"),
        )
        .unwrap();
        assert!(
            !readme.contains("in the team dir"),
            "README.md still claims launched sessions start in the team dir instead of the sender's workspace"
        );
    }
}
