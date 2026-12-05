//! Read-only discovery of external Antigravity CLI (`agy`) conversations stored in
//! `~/.gemini/antigravity-cli/conversation_summaries.db`.
//!
//! Never writes to or locks the CLI's database; opens strictly with `SQLITE_OPEN_READ_ONLY`
//! and matches conversations whose `workspace_uris` JSON array references the project's workspace.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anvil_projects::{HarnessKind, WorkerId};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};

use crate::agy_local::DEFAULT_AGY_MODEL;
use crate::error::Result;
use crate::pi_sessions::truncate_line;
use crate::types::ExternalSessionSummary;

/// Default path to Antigravity CLI's local conversation summaries SQLite database.
pub fn default_agy_summaries_db() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ANVIL_AGY_DB")
        && !explicit.trim().is_empty()
    {
        return Some(PathBuf::from(explicit.trim()));
    }
    let home = std::env::var("HOME").ok()?;
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join("antigravity-cli")
            .join("conversation_summaries.db"),
    )
}

/// Parse timestamps persisted by `agy` (RFC3339 or space-separated `YYYY-MM-DD HH:MM:SS.nnnnnnnnn+00:00`).
pub fn parse_agy_timestamp(raw: &str) -> DateTime<Utc> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Utc::now();
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt.with_timezone(&Utc);
    }
    let normalized = trimmed.replacen(' ', "T", 1);
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return dt.with_timezone(&Utc);
    }
    Utc::now()
}

fn normalize_ws_path_str(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let decoded = stripped.replace("%20", " ");
    let without_trailing = decoded.trim_end_matches('/');
    if without_trailing.is_empty() && decoded.starts_with('/') {
        "/".to_string()
    } else {
        without_trailing.to_string()
    }
}

/// Check whether a serialized JSON array of `workspace_uris` (e.g. `["file:///path/to/repo"]`)
/// matches either the raw or canonicalized workspace path.
pub fn workspace_uris_match(workspace_uris_json: &str, raw_ws: &str, canon_ws: &str) -> bool {
    let Ok(uris) = serde_json::from_str::<Vec<String>>(workspace_uris_json) else {
        return false;
    };
    let target_raw = normalize_ws_path_str(raw_ws);
    let target_canon = normalize_ws_path_str(canon_ws);
    uris.iter().any(|uri| {
        let candidate = normalize_ws_path_str(uri);
        !candidate.is_empty() && (candidate == target_raw || candidate == target_canon)
    })
}

/// Discover read-only external Antigravity CLI conversations matching `workspace_path`,
/// ordered most-recently-modified first.
pub fn discover_agy_external_sessions(
    db_path: &Path,
    worker_id: &WorkerId,
    workspace_path: &str,
    max_sessions: usize,
) -> Result<Vec<ExternalSessionSummary>> {
    if max_sessions == 0 || !db_path.is_file() {
        return Ok(Vec::new());
    }

    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Ok(Vec::new());
    };
    let _ = conn.busy_timeout(Duration::from_millis(500));

    let raw_ws = workspace_path.trim();
    let canon_ws = std::fs::canonicalize(raw_ws)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| raw_ws.to_string());

    let sql = "SELECT conversation_id, title, preview, step_count, last_modified_time, workspace_uris \
               FROM conversation_summaries \
               WHERE COALESCE(parent_conversation_id, '') = '' \
               ORDER BY last_modified_time DESC \
               LIMIT 500";
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Ok(Vec::new());
    };

    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    }) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for row in rows.flatten() {
        let (conv_id, title, preview, step_count, last_modified_time, workspace_uris) = row;
        if conv_id.trim().is_empty() || !workspace_uris_match(&workspace_uris, raw_ws, &canon_ws) {
            continue;
        }

        let clean_title = truncate_line(&title, 140);
        let clean_preview = truncate_line(&preview, 220);
        let summary = if !clean_title.is_empty() {
            clean_title.clone()
        } else if !clean_preview.is_empty() {
            clean_preview.clone()
        } else {
            format!("agy conversation {conv_id}")
        };

        let mut recent_turns = Vec::new();
        if !clean_title.is_empty() {
            recent_turns.push(clean_title);
        }
        if !clean_preview.is_empty() && !recent_turns.contains(&clean_preview) {
            recent_turns.push(clean_preview);
        }

        out.push(ExternalSessionSummary {
            session_id: conv_id.clone(),
            session_ref: conv_id,
            worker_id: worker_id.clone(),
            harness_kind: HarnessKind::Agy,
            cwd: canon_ws.clone(),
            model: DEFAULT_AGY_MODEL.to_string(),
            cursor: step_count.max(0) as u64,
            summary,
            recent_turns,
            updated_at: parse_agy_timestamp(&last_modified_time),
        });
        if out.len() >= max_sessions {
            break;
        }
    }

    Ok(out)
}
