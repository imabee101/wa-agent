//! State directory handling.
//!
//! Everything wa-agent persists lives under one directory:
//!   - `session.db`  — the WhatsApp linked-device session (equivalent to
//!     account access; never share, commit, or paste it anywhere).
//!   - `inbox.jsonl` — messages captured by `poll`, one JSON object per line.
//!   - `cursor.json` — last poll bookkeeping.
//!   - `qr.png`      — the most recent pairing QR code (overwritten on refresh).
//!
//! Resolution order: `--state-dir` flag > `WA_AGENT_STATE` env var >
//! `$HOME/.config/wa-agent`. No personal paths are hardcoded.

use std::path::PathBuf;

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct StateDir {
    pub root: PathBuf,
}

impl StateDir {
    pub fn resolve(cli_override: Option<PathBuf>) -> Self {
        if let Some(dir) = cli_override {
            return Self { root: dir };
        }
        if let Ok(dir) = std::env::var("WA_AGENT_STATE") {
            if !dir.trim().is_empty() {
                return Self {
                    root: PathBuf::from(dir),
                };
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        Self {
            root: PathBuf::from(home).join(".config").join("wa-agent"),
        }
    }

    /// Create the directory with restrictive permissions (Unix only; on
    /// other platforms this is a plain create_dir_all).
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("creating state dir {}", self.root.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub fn session_db(&self) -> PathBuf {
        self.root.join("session.db")
    }

    pub fn inbox_path(&self) -> PathBuf {
        self.root.join("inbox.jsonl")
    }

    pub fn cursor_path(&self) -> PathBuf {
        self.root.join("cursor.json")
    }

    pub fn qr_path(&self) -> PathBuf {
        self.root.join("qr.png")
    }

    pub fn session_exists(&self) -> bool {
        self.session_db().exists()
    }

    /// Best-effort tightening of a file's permissions (Unix only).
    pub fn restrict_file(path: &std::path::Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
}
