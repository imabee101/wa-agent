//! WhatsApp session operations, built on `whatsapp-rust` 0.7.
//!
//! # Presence model (enforced here, not just documented)
//!
//! wa-agent is disconnected by default. It connects only inside `poll`,
//! `send`, `mark_read`, `status`, and `pair`, and disconnects as soon as the
//! operation finishes. There is no daemon, no listener, and no background
//! task holding a connection open.
//!
//! On every connection we immediately send presence `unavailable`
//! (offline) and we NEVER:
//!   - send presence `available` / "online",
//!   - send typing / chat-state indicators (those APIs are never called),
//!   - mark messages read (except the explicit `mark_read` operation),
//!   - subscribe to anyone's presence.
//!
//! Honest limitation: the underlying library emits an `available` stanza
//! during its own (re)connect sequence, before our `unavailable` stanza
//! lands. A contact could therefore glimpse a brief online flash in the
//! seconds around a poll/send. The design keeps that window short and
//! infrequent (brief scheduled polls, not a standing connection) —
//! presence is *minimized*, not cryptographically zero. If absolute
//! invisibility is ever required, do not connect at all.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use tokio::sync::Mutex;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::{Bot, BotHandle, Client, Jid, MessageContext, MessageExt, SqliteStore};

use crate::inbox::{self, InboxMessage};
use crate::state::StateDir;

/// Parse a `--to` value: bare digits (with optional `+`, spaces, dashes)
/// become a user JID; anything containing `@` is parsed as a JID as-is
/// (covers `@s.whatsapp.net` users and `@g.us` groups).
pub fn parse_jid(input: &str) -> Result<Jid> {
    let trimmed = input.trim();
    if trimmed.contains('@') {
        return trimmed
            .parse::<Jid>()
            .map_err(|e| anyhow!("invalid JID {trimmed:?}: {e}"));
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        bail!("--to must be a phone number or a JID, got {input:?}");
    }
    format!("{digits}@s.whatsapp.net")
        .parse::<Jid>()
        .map_err(|e| anyhow!("invalid JID for {digits}: {e}"))
}

fn message_to_inbox(ctx: &MessageContext) -> InboxMessage {
    let ts = ctx.info.timestamp.timestamp();
    InboxMessage {
        id: ctx.info.id.clone(),
        chat: ctx.info.source.chat.to_string(),
        sender: ctx.info.source.sender.to_string(),
        sender_name: ctx.info.push_name.clone(),
        from_me: ctx.info.source.is_from_me,
        is_group: ctx.info.source.is_group,
        timestamp: ts,
        timestamp_rfc3339: ctx.info.timestamp.to_rfc3339(),
        text: ctx.message.text_content().map(|s| s.to_string()),
        media_type: ctx.info.media_type.clone(),
        read: false,
    }
}

/// Best-effort "go offline" right after a connection is established.
/// Errors are swallowed on purpose: a missing push name (fresh pair) must
/// not fail the operation; the next connection retries.
async fn go_offline(client: &Arc<Client>) {
    let _ = client.presence().set_unavailable().await;
}

/// Wait until the client reports logged-in, or the timeout elapses.
async fn wait_logged_in(client: &Arc<Client>, timeout: Duration) -> bool {
    let start = tokio::time::Instant::now();
    loop {
        if client.is_logged_in() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

struct Collected {
    messages: Arc<Mutex<Vec<InboxMessage>>>,
}

/// Spawn a bot that collects incoming messages into `sink` (if given) and
/// forces presence unavailable on connect.
async fn spawn_bot(
    state: &StateDir,
    skip_history_sync: bool,
    sink: Option<Arc<Mutex<Vec<InboxMessage>>>>,
) -> Result<BotHandle> {
    let store = SqliteStore::new(state.session_db().to_str().unwrap_or("session.db"))
        .await
        .context("opening session store")?;
    let mut builder = Bot::builder().with_backend(store).on_connected(|client| async move {
        go_offline(&client).await;
    });
    if skip_history_sync {
        builder = builder.skip_history_sync();
    }
    if let Some(sink) = sink {
        builder = builder.on_message(move |ctx| {
            let sink = sink.clone();
            async move {
                let msg = message_to_inbox(&ctx);
                sink.lock().await.push(msg);
            }
        });
    }
    let bot = builder.build().await.context("building WhatsApp bot")?;
    Ok(bot.spawn())
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Status {
    pub session_exists: bool,
    pub session_path: String,
    pub paired: bool,
    pub connected: bool,
    pub phone_jid: Option<String>,
    pub lid_jid: Option<String>,
    pub push_name: Option<String>,
    pub error: Option<String>,
}

pub async fn status(state: &StateDir) -> Result<Status> {
    if !state.session_exists() {
        return Ok(Status {
            session_exists: false,
            session_path: state.session_db().display().to_string(),
            paired: false,
            connected: false,
            phone_jid: None,
            lid_jid: None,
            push_name: None,
            error: Some("no session found; run `wa-agent pair` first".to_string()),
        });
    }
    // Brief connection only: skip history sync so this returns fast.
    let handle = spawn_bot(state, true, None).await?;
    let client = handle.client();
    let logged_in = wait_logged_in(&client, Duration::from_secs(20)).await;
    let st = Status {
        session_exists: true,
        session_path: state.session_db().display().to_string(),
        paired: logged_in,
        connected: client.is_connected(),
        phone_jid: client.pn().map(|j| j.to_string()),
        lid_jid: client.lid().map(|j| j.to_string()),
        push_name: {
            let name = client.push_name();
            if name.is_empty() {
                None
            } else {
                Some(name)
            }
        },
        error: if logged_in {
            None
        } else {
            Some("session exists but login did not complete within 20s".to_string())
        },
    };
    handle.shutdown().await;
    Ok(st)
}

// ---------------------------------------------------------------------------
// poll
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct PollResult {
    pub connected: bool,
    pub paired: bool,
    pub window_secs: u64,
    pub messages_received: usize,
    pub messages_new: usize,
    pub messages_total: usize,
    pub last_poll_at: String,
}

/// Connect, collect messages for `window_secs`, append new ones to the
/// local inbox, then disconnect. Never sends presence available, typing
/// indicators, or read receipts.
pub async fn poll(state: &StateDir, window_secs: u64) -> Result<PollResult> {
    if !state.session_exists() {
        bail!("no session found; run `wa-agent pair` first");
    }
    let collected = Collected {
        messages: Arc::new(Mutex::new(Vec::new())),
    };
    let handle = spawn_bot(state, false, Some(collected.messages.clone())).await?;
    let client = handle.client();
    let logged_in = wait_logged_in(&client, Duration::from_secs(30)).await;
    if logged_in {
        // Counter the library's own connect-time `available` stanza.
        go_offline(&client).await;
        tokio::time::sleep(Duration::from_secs(window_secs)).await;
    }
    handle.shutdown().await;

    let received = collected.messages.lock().await.clone();
    let received_count = received.len();
    let new_count = inbox::append_new(&state.inbox_path(), &received)?;
    let total = inbox::load_all(&state.inbox_path())?.len();
    let now = chrono::Utc::now();
    let cursor = serde_json::json!({
        "last_poll_at": now.to_rfc3339(),
        "messages_received": received_count,
        "messages_new": new_count,
        "messages_total": total,
    });
    std::fs::write(state.cursor_path(), serde_json::to_string_pretty(&cursor)?)?;
    StateDir::restrict_file(&state.cursor_path());

    Ok(PollResult {
        connected: logged_in,
        paired: logged_in,
        window_secs,
        messages_received: received_count,
        messages_new: new_count,
        messages_total: total,
        last_poll_at: now.to_rfc3339(),
    })
}

// ---------------------------------------------------------------------------
// send
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SendResult {
    pub sent: bool,
    pub to: String,
    pub message_id: Option<String>,
    pub dry_run: bool,
}

pub async fn send(state: &StateDir, to: &str, text: &str, dry_run: bool) -> Result<SendResult> {
    let jid = parse_jid(to)?;
    if dry_run {
        return Ok(SendResult {
            sent: false,
            to: jid.to_string(),
            message_id: None,
            dry_run: true,
        });
    }
    if !state.session_exists() {
        bail!("no session found; run `wa-agent pair` first");
    }
    let handle = spawn_bot(state, true, None).await?;
    let client = handle.client();
    let logged_in = wait_logged_in(&client, Duration::from_secs(60)).await;
    if !logged_in {
        handle.shutdown().await;
        bail!("not paired or login did not complete; run `wa-agent pair` first");
    }
    go_offline(&client).await;
    let result = client
        .send_text(jid.clone(), text.to_string())
        .await
        .context("sending message")?;
    handle.shutdown().await;
    Ok(SendResult {
        sent: true,
        to: jid.to_string(),
        message_id: Some(result.message_id),
        dry_run: false,
    })
}

// ---------------------------------------------------------------------------
// mark_read (explicit opt-in only)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct MarkReadResult {
    pub marked: usize,
    pub chat: String,
    pub receipt_sent: bool,
}

pub async fn mark_read(state: &StateDir, chat: &str, message_ids: &[String]) -> Result<MarkReadResult> {
    if !state.session_exists() {
        bail!("no session found; run `wa-agent pair` first");
    }
    // Resolve (chat, sender) pairs from the local inbox so group receipts
    // carry the required sender.
    let stored = inbox::load_all(&state.inbox_path())?;
    let mut by_key: std::collections::HashMap<(String, String), Vec<String>> =
        std::collections::HashMap::new();
    for msg in stored.iter().filter(|m| message_ids.contains(&m.id)) {
        by_key
            .entry((msg.chat.clone(), msg.sender.clone()))
            .or_default()
            .push(msg.id.clone());
    }
    // Fall back to the requested chat with no sender (valid for DMs).
    if by_key.is_empty() {
        by_key.insert((chat.to_string(), String::new()), message_ids.to_vec());
    }

    let handle = spawn_bot(state, true, None).await?;
    let client = handle.client();
    let logged_in = wait_logged_in(&client, Duration::from_secs(60)).await;
    if !logged_in {
        handle.shutdown().await;
        bail!("not paired or login did not complete; run `wa-agent pair` first");
    }
    go_offline(&client).await;
    let mut marked = 0;
    for ((chat_jid_str, sender_str), ids) in &by_key {
        let chat_jid = parse_jid(chat_jid_str)?;
        let sender_opt = if sender_str.is_empty() {
            None
        } else {
            Some(parse_jid(sender_str)?)
        };
        let id_refs: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
        client
            .mark_as_read(&chat_jid, sender_opt.as_ref(), &id_refs)
            .await
            .context("sending read receipt")?;
        marked += ids.len();
    }
    handle.shutdown().await;
    let local = inbox::mark_read_local(&state.inbox_path(), message_ids)?;
    let _ = local;
    Ok(MarkReadResult {
        marked,
        chat: chat.to_string(),
        receipt_sent: true,
    })
}

// ---------------------------------------------------------------------------
// pair
// ---------------------------------------------------------------------------

pub struct PairOptions {
    pub phone: Option<String>,
    pub code: Option<String>,
    pub qr_out: Option<std::path::PathBuf>,
    pub timeout_secs: u64,
}

#[derive(Debug, Serialize)]
pub struct PairResult {
    pub paired: bool,
    pub phone_jid: Option<String>,
    pub push_name: Option<String>,
    pub qr_png: Option<String>,
    pub session_path: String,
}

fn save_qr_png(code: &str, path: &std::path::Path) -> Result<()> {
    use image::Luma;
    let qr = qrcode::QrCode::new(code.as_bytes()).context("building QR code")?;
    let img = qr.render::<Luma<u8>>().min_dimensions(256, 256).build();
    img.save(path).context("saving QR PNG")?;
    StateDir::restrict_file(path);
    Ok(())
}

pub async fn pair(state: &StateDir, opts: PairOptions) -> Result<PairResult> {
    let store = SqliteStore::new(state.session_db().to_str().unwrap_or("session.db"))
        .await
        .context("opening session store")?;
    let qr_path = opts.qr_out.clone().unwrap_or_else(|| state.qr_path());
    let qr_path_for_handler = qr_path.clone();

    let mut builder = Bot::builder()
        .with_backend(store)
        .on_connected(|client| async move {
            go_offline(&client).await;
        })
        .on_qr_code(move |code, _timeout| {
            let qr_path = qr_path_for_handler.clone();
            async move {
                println!("Scan this QR code with WhatsApp:");
                println!("{code}");
                match save_qr_png(&code, &qr_path) {
                    Ok(()) => println!("QR PNG saved to {}", qr_path.display()),
                    Err(e) => eprintln!("warning: could not save QR PNG: {e:#}"),
                }
            }
        })
        .on_pair_code(|code, _timeout| async move {
            println!("Enter this pairing code on your phone (WhatsApp > Linked Devices > Link with phone number):");
            println!("{code}");
        });

    if let Some(phone) = &opts.phone {
        let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            bail!("--phone must contain digits");
        }
        builder = builder.with_pair_code(PairCodeOptions {
            phone_number: digits,
            show_push_notification: true,
            custom_code: opts.code.clone(),
            ..Default::default()
        });
    }

    let bot = builder.build().await.context("building WhatsApp bot")?;
    let handle = bot.spawn();
    let client = handle.client();
    println!("Waiting for pairing (timeout {}s)...", opts.timeout_secs);
    println!("On your phone: WhatsApp > Settings > Linked Devices > Link a Device, then scan the QR code above.");
    let logged_in = wait_logged_in(&client, Duration::from_secs(opts.timeout_secs)).await;
    let result = PairResult {
        paired: logged_in,
        phone_jid: client.pn().map(|j| j.to_string()),
        push_name: {
            let name = client.push_name();
            if name.is_empty() {
                None
            } else {
                Some(name)
            }
        },
        qr_png: if opts.phone.is_none() {
            Some(qr_path.display().to_string())
        } else {
            None
        },
        session_path: state.session_db().display().to_string(),
    };
    handle.shutdown().await;
    StateDir::restrict_file(&state.session_db());
    if !logged_in {
        bail!(
            "pairing did not complete within {}s; re-run `wa-agent pair` to try again",
            opts.timeout_secs
        );
    }
    Ok(result)
}
