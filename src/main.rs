//! wa-agent: an agent-tailored WhatsApp CLI.
//!
//! Presence model: disconnected by default. The only operations that ever
//! connect are `pair`, `status`, `poll`, `send`, and `mark-read`, and each
//! disconnects when it finishes. See `wa.rs` for the enforced rules and
//! `README.md` for the recommended polling schedule.

mod inbox;
mod mcp;
mod state;
mod wa;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::Serialize;
use state::StateDir;

#[derive(Parser)]
#[command(name = "wa-agent", version, about = "Agent-tailored WhatsApp CLI: poll-based, presence-safe, never online by default")]
struct Cli {
    /// Override the state directory (default: $WA_AGENT_STATE or ~/.config/wa-agent).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Pair a new device: print a QR code (and save a QR PNG) or use a
    /// phone-number pairing code. The session is persisted so later runs
    /// reuse it without re-pairing.
    Pair {
        /// Phone number (digits, with country code) for pair-code linking
        /// instead of QR scanning.
        #[arg(long)]
        phone: Option<String>,
        /// Custom 8-character pairing code (only with --phone).
        #[arg(long)]
        code: Option<String>,
        /// Where to save the QR PNG (default: <state-dir>/qr.png).
        #[arg(long)]
        qr_out: Option<PathBuf>,
        /// Seconds to wait for pairing to complete.
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
    },
    /// Report whether a session exists, whether it is paired, and the
    /// linked account identity. Uses a brief connection at most.
    Status,
    /// Connect, collect new messages into the local inbox, disconnect.
    /// Never sends presence "available", typing indicators, or read receipts.
    Poll {
        /// Seconds to stay connected collecting messages (default 60).
        #[arg(long, default_value_t = 60)]
        window_secs: u64,
    },
    /// Connect, send exactly one message, disconnect.
    Send {
        /// Recipient phone number (digits, country code) or JID.
        #[arg(long)]
        to: String,
        /// Exact message text to send.
        #[arg(long)]
        text: String,
        /// Validate the recipient and print what would be sent, send nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// List recent chats from the local inbox (no connection needed).
    Chats,
    /// Show messages for one chat from the local inbox (no connection needed).
    Messages {
        /// Chat JID (as shown by `chats`).
        #[arg(long)]
        chat: String,
        /// Only messages with a timestamp greater than this Unix time.
        #[arg(long)]
        since: Option<i64>,
        /// Maximum messages to return (0 = no cap).
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Oldest-first instead of the default newest-first.
        #[arg(long)]
        oldest_first: bool,
    },
    /// Explicitly send read receipts for the given messages (opt-in only;
    /// nothing in wa-agent ever marks messages read automatically).
    MarkRead {
        /// Chat JID the messages belong to.
        #[arg(long)]
        chat: String,
        /// Comma-separated message ids.
        #[arg(long, value_delimiter = ',')]
        message_ids: Vec<String>,
    },
    /// Run the MCP server over stdio (JSON-RPC 2.0, newline-delimited).
    Mcp,
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let state = StateDir::resolve(cli.state_dir);
    state.ensure()?;

    match cli.command {
        Commands::Pair {
            phone,
            code,
            qr_out,
            timeout_secs,
        } => {
            let result = wa::pair(
                &state,
                wa::PairOptions {
                    phone,
                    code,
                    qr_out,
                    timeout_secs,
                },
            )
            .await?;
            print_json(&result)?;
        }
        Commands::Status => {
            let result = wa::status(&state).await?;
            print_json(&result)?;
        }
        Commands::Poll { window_secs } => {
            let result = wa::poll(&state, window_secs).await?;
            print_json(&result)?;
        }
        Commands::Send { to, text, dry_run } => {
            let result = wa::send(&state, &to, &text, dry_run).await?;
            print_json(&result)?;
        }
        Commands::Chats => {
            let messages = inbox::load_all(&state.inbox_path())?;
            let chats = inbox::list_chats(&messages);
            print_json(&serde_json::json!({ "chats": chats }))?;
        }
        Commands::Messages {
            chat,
            since,
            limit,
            oldest_first,
        } => {
            let messages = inbox::load_all(&state.inbox_path())?;
            let out = inbox::messages_for(&messages, &chat, since, limit, oldest_first);
            print_json(&serde_json::json!({ "chat": chat, "messages": out }))?;
        }
        Commands::MarkRead { chat, message_ids } => {
            let result = wa::mark_read(&state, &chat, &message_ids).await?;
            print_json(&result)?;
        }
        Commands::Mcp => {
            mcp::run_stdio(&state).await?;
        }
    }
    Ok(())
}
