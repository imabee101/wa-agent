//! Minimal MCP server over stdio (JSON-RPC 2.0, newline-delimited).
//!
//! Deliberately hand-rolled instead of using an MCP SDK: the protocol
//! surface wa-agent needs is small (initialize, tools/list, tools/call,
//! ping), and a dependency-free implementation keeps the binary auditable
//! and removes a whole class of SDK-version risk. It speaks the same wire
//! format any MCP client expects.
//!
//! Tools and their strict input schemas:
//!   wa_status          {} — session/paired/identity report.
//!   wa_poll            {window_secs?} — connect, collect, disconnect.
//!   wa_list_chats      {} — chats from the local inbox (no connection).
//!   wa_fetch_messages  {chat, since?, limit?, oldest_first?} — local inbox.
//!   wa_send_message    {to, text, dry_run?} — connect, send one, disconnect.
//!   wa_mark_read       {chat, message_ids[]} — explicit opt-in only.
//!   wa_search_contacts {query?} — contacts seen in the local inbox.
//!
//! The server itself performs no approval: the calling agent must have the
//! user's approval for the exact recipient and exact text before calling
//! `wa_send_message` (see SKILL.md). The binary enforces the presence
//! rules; approval is a policy the agent layer owns.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::inbox;
use crate::state::StateDir;
use crate::wa;

fn tool_schema(properties: Value, required: Vec<&str>) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn tools_list() -> Value {
    json!([
        {
            "name": "wa_status",
            "description": "Report whether a WhatsApp session exists, whether it is paired, and the linked account identity. Uses a brief connection at most.",
            "inputSchema": tool_schema(json!({}), vec![]),
        },
        {
            "name": "wa_poll",
            "description": "Connect, collect new messages into the local inbox, then disconnect. Never sends presence available, typing indicators, or read receipts.",
            "inputSchema": tool_schema(json!({
                "window_secs": {"type": "integer", "minimum": 1, "maximum": 600, "description": "Seconds to stay connected collecting messages (default 60)."}
            }), vec![]),
        },
        {
            "name": "wa_list_chats",
            "description": "List recent chats from the local inbox. No connection is made.",
            "inputSchema": tool_schema(json!({}), vec![]),
        },
        {
            "name": "wa_fetch_messages",
            "description": "Fetch messages for one chat from the local inbox, newest-first by default. No connection is made.",
            "inputSchema": tool_schema(json!({
                "chat": {"type": "string", "description": "Chat JID as shown by wa_list_chats."},
                "since": {"type": "integer", "description": "Only messages with a Unix timestamp greater than this."},
                "limit": {"type": "integer", "minimum": 0, "description": "Maximum messages to return, 0 = no cap (default 50)."},
                "oldest_first": {"type": "boolean", "description": "Return oldest-first instead of newest-first."}
            }), vec!["chat"]),
        },
        {
            "name": "wa_send_message",
            "description": "Connect, send exactly one message, disconnect. The caller must already hold the user's approval for this exact recipient and exact text.",
            "inputSchema": tool_schema(json!({
                "to": {"type": "string", "description": "Recipient phone number (digits, country code) or JID."},
                "text": {"type": "string", "description": "Exact message text to send."},
                "dry_run": {"type": "boolean", "description": "Validate and report what would be sent without sending."}
            }), vec!["to", "text"]),
        },
        {
            "name": "wa_mark_read",
            "description": "Explicitly send read receipts for the given messages. Opt-in only: nothing in wa-agent marks messages read automatically.",
            "inputSchema": tool_schema(json!({
                "chat": {"type": "string", "description": "Chat JID the messages belong to."},
                "message_ids": {"type": "array", "items": {"type": "string"}, "description": "Message ids to mark read."}
            }), vec!["chat", "message_ids"]),
        },
        {
            "name": "wa_search_contacts",
            "description": "Search contacts seen in the local inbox by JID or display name. No connection is made.",
            "inputSchema": tool_schema(json!({
                "query": {"type": "string", "description": "Case-insensitive substring to match; empty returns all contacts."}
            }), vec![]),
        },
    ])
}

fn req_str(args: &Value, field: &str) -> Result<String> {
    args.get(field)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("missing or non-string required field: {field}"))
}

fn opt_str(args: &Value, field: &str) -> Result<Option<String>> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| anyhow!("field {field} must be a string")),
    }
}

fn opt_i64(args: &Value, field: &str) -> Result<Option<i64>> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| anyhow!("field {field} must be an integer")),
    }
}

fn opt_usize(args: &Value, field: &str, default: usize) -> Result<usize> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .map(|n| n as usize)
            .ok_or_else(|| anyhow!("field {field} must be a non-negative integer")),
    }
}

fn opt_bool(args: &Value, field: &str, default: bool) -> Result<bool> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| anyhow!("field {field} must be a boolean")),
    }
}

async fn call_tool(state: &StateDir, name: &str, args: Value) -> Result<Value> {
    match name {
        "wa_status" => Ok(serde_json::to_value(wa::status(state).await?)?),
        "wa_poll" => {
            let window = opt_usize(&args, "window_secs", 60)? as u64;
            if !(1..=600).contains(&window) {
                return Err(anyhow!("window_secs must be between 1 and 600"));
            }
            Ok(serde_json::to_value(wa::poll(state, window).await?)?)
        }
        "wa_list_chats" => {
            let messages = inbox::load_all(&state.inbox_path())?;
            Ok(json!({ "chats": inbox::list_chats(&messages) }))
        }
        "wa_fetch_messages" => {
            let chat = req_str(&args, "chat")?;
            let since = opt_i64(&args, "since")?;
            let limit = opt_usize(&args, "limit", 50)?;
            let oldest_first = opt_bool(&args, "oldest_first", false)?;
            let messages = inbox::load_all(&state.inbox_path())?;
            let out = inbox::messages_for(&messages, &chat, since, limit, oldest_first);
            Ok(json!({ "chat": chat, "messages": out }))
        }
        "wa_send_message" => {
            let to = req_str(&args, "to")?;
            let text = req_str(&args, "text")?;
            let dry_run = opt_bool(&args, "dry_run", false)?;
            Ok(serde_json::to_value(
                wa::send(state, &to, &text, dry_run).await?,
            )?)
        }
        "wa_mark_read" => {
            let chat = req_str(&args, "chat")?;
            let ids = args
                .get("message_ids")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("missing or non-array required field: message_ids"))?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .ok_or_else(|| anyhow!("message_ids entries must be strings"))
                })
                .collect::<Result<Vec<String>>>()?;
            Ok(serde_json::to_value(
                wa::mark_read(state, &chat, &ids).await?,
            )?)
        }
        "wa_search_contacts" => {
            let query = opt_str(&args, "query")?.unwrap_or_default();
            let messages = inbox::load_all(&state.inbox_path())?;
            Ok(json!({ "contacts": inbox::search_contacts(&messages, &query) }))
        }
        other => Err(anyhow!("unknown tool: {other}")),
    }
}

pub async fn run_stdio(state: &StateDir) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = reader.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue, // Ignore malformed lines; MCP clients retry.
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        // Notifications (no `id`) get no response.
        let is_notification = req.get("id").is_none();

        let response: Option<Value> = match method {
            "initialize" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "wa-agent", "version": env!("CARGO_PKG_VERSION") },
                },
            })),
            "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
            "tools/list" => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools_list() },
            })),
            "tools/call" => {
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                let name = params
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                match call_tool(state, &name, args).await {
                    Ok(value) => Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": serde_json::to_string(&value)? }],
                            "structuredContent": value,
                        },
                    })),
                    Err(e) => Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("{e:#}") },
                    })),
                }
            }
            _ if is_notification => None,
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") },
            })),
        };

        if let Some(resp) = response {
            stdout
                .write_all(serde_json::to_string(&resp)?.as_bytes())
                .await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}
