//! Local inbox store: messages captured by `poll`, kept as JSONL.
//!
//! This is deliberately separate from the WhatsApp session database. The
//! inbox is the agent's working copy: `chats`, `messages`, and contact
//! search all read from here, so answering questions about past messages
//! never requires a connection at all.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// One captured message. `id` is the WhatsApp message id, namespaced by chat
/// in the dedupe key (`chat + "\n" + id`) so ids are stable for pagination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxMessage {
    pub id: String,
    pub chat: String,
    pub sender: String,
    pub sender_name: String,
    pub from_me: bool,
    pub is_group: bool,
    /// Unix timestamp (seconds) from the message envelope.
    pub timestamp: i64,
    pub timestamp_rfc3339: String,
    pub text: Option<String>,
    pub media_type: String,
    /// Local-only flag. This is NOT a WhatsApp read receipt: it only records
    /// that `mark-read` was explicitly run for this message.
    pub read: bool,
}

impl InboxMessage {
    pub fn dedupe_key(&self) -> String {
        format!("{}\n{}", self.chat, self.id)
    }
}

pub fn load_all(path: &Path) -> Result<Vec<InboxMessage>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data = std::fs::read_to_string(path)?;
    let mut out = Vec::new();
    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<InboxMessage>(line) {
            out.push(msg);
        }
    }
    Ok(out)
}

/// Append messages, skipping ones already stored (same chat + id).
/// Returns the number of newly stored messages.
pub fn append_new(path: &Path, messages: &[InboxMessage]) -> Result<usize> {
    let existing = load_all(path)?;
    let mut known: std::collections::HashSet<String> =
        existing.iter().map(|m| m.dedupe_key()).collect();
    let mut new_count = 0;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    use std::io::Write;
    for msg in messages {
        if known.insert(msg.dedupe_key()) {
            writeln!(file, "{}", serde_json::to_string(msg)?)?;
            new_count += 1;
        }
    }
    Ok(new_count)
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatSummary {
    pub chat: String,
    /// Best-known display name (sender push name for DMs, else the chat JID).
    pub name: String,
    pub is_group: bool,
    pub message_count: usize,
    pub last_timestamp: i64,
    pub last_timestamp_rfc3339: String,
    pub last_text: Option<String>,
    pub last_sender: String,
}

pub fn list_chats(messages: &[InboxMessage]) -> Vec<ChatSummary> {
    let mut by_chat: HashMap<String, Vec<&InboxMessage>> = HashMap::new();
    for msg in messages {
        by_chat.entry(msg.chat.clone()).or_default().push(msg);
    }
    let mut chats: Vec<ChatSummary> = by_chat
        .into_iter()
        .map(|(chat, mut msgs)| {
            msgs.sort_by_key(|m| m.timestamp);
            let last = msgs.last().unwrap();
            let is_group = last.is_group;
            let name = if is_group {
                chat.clone()
            } else if !last.from_me && !last.sender_name.is_empty() {
                last.sender_name.clone()
            } else {
                chat.clone()
            };
            ChatSummary {
                chat,
                name,
                is_group,
                message_count: msgs.len(),
                last_timestamp: last.timestamp,
                last_timestamp_rfc3339: last.timestamp_rfc3339.clone(),
                last_text: last.text.clone(),
                last_sender: last.sender.clone(),
            }
        })
        .collect();
    chats.sort_by_key(|c| std::cmp::Reverse(c.last_timestamp));
    chats
}

/// Messages for one chat. Default is newest-first; `oldest_first` reverses.
/// `since` filters to messages with timestamp strictly greater than it.
/// `limit` caps the result (0 = no cap).
pub fn messages_for(
    messages: &[InboxMessage],
    chat: &str,
    since: Option<i64>,
    limit: usize,
    oldest_first: bool,
) -> Vec<InboxMessage> {
    let mut out: Vec<InboxMessage> = messages
        .iter()
        .filter(|m| m.chat == chat)
        .filter(|m| since.map(|s| m.timestamp > s).unwrap_or(true))
        .cloned()
        .collect();
    if oldest_first {
        out.sort_by_key(|m| m.timestamp);
    } else {
        out.sort_by_key(|m| std::cmp::Reverse(m.timestamp));
    }
    if limit > 0 {
        out.truncate(limit);
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct Contact {
    pub jid: String,
    pub name: String,
    pub message_count: usize,
    pub last_timestamp: i64,
}

/// Contacts seen in the local inbox (senders of captured messages).
/// `query` matches case-insensitively against JID or display name.
pub fn search_contacts(messages: &[InboxMessage], query: &str) -> Vec<Contact> {
    let q = query.to_lowercase();
    let mut by_jid: HashMap<String, (String, usize, i64)> = HashMap::new();
    for msg in messages {
        if msg.from_me {
            continue;
        }
        let entry = by_jid
            .entry(msg.sender.clone())
            .or_insert_with(|| (msg.sender_name.clone(), 0, 0));
        entry.1 += 1;
        entry.2 = entry.2.max(msg.timestamp);
        if entry.0.is_empty() && !msg.sender_name.is_empty() {
            entry.0 = msg.sender_name.clone();
        }
    }
    let mut out: Vec<Contact> = by_jid
        .into_iter()
        .filter(|(jid, (name, _, _))| {
            q.is_empty() || jid.to_lowercase().contains(&q) || name.to_lowercase().contains(&q)
        })
        .map(|(jid, (name, count, last))| Contact {
            jid,
            name,
            message_count: count,
            last_timestamp: last,
        })
        .collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.last_timestamp));
    out
}

/// Set the local-only `read` flag for the given message ids. This does not
/// send anything to WhatsApp; the receipt itself is sent by `mark_read`.
pub fn mark_read_local(path: &Path, ids: &[String]) -> Result<usize> {
    let mut messages = load_all(path)?;
    let mut changed = 0;
    for msg in messages.iter_mut() {
        if ids.contains(&msg.id) && !msg.read {
            msg.read = true;
            changed += 1;
        }
    }
    if changed > 0 {
        let mut content = String::new();
        for msg in &messages {
            content.push_str(&serde_json::to_string(msg)?);
            content.push('\n');
        }
        std::fs::write(path, content)?;
    }
    Ok(changed)
}
