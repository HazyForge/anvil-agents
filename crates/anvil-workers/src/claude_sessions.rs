use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anvil_projects::{HarnessKind, WorkerId};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::claude_local::DEFAULT_CLAUDE_MODEL;
use crate::error::Result;
use crate::pi_sessions::truncate_line;
use crate::types::ExternalSessionSummary;

/// Default local Claude Code projects directory (`$CLAUDE_CONFIG_DIR/projects` or `~/.claude/projects`).
pub fn default_claude_projects_root() -> Option<PathBuf> {
    if let Ok(cfg_dir) = std::env::var("CLAUDE_CONFIG_DIR")
        && !cfg_dir.trim().is_empty()
    {
        return Some(PathBuf::from(cfg_dir.trim()).join("projects"));
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".claude/projects"))
}

/// Encode a workspace path into Claude Code's project folder slug
/// (e.g. `/home/user/CodingFiles/app` -> `-home-user-CodingFiles-app`,
/// `/home/user/.local/state` -> `-home-user--local-state`).
pub fn encode_claude_project_dir_name(workspace_path: &str) -> String {
    let trimmed = workspace_path.trim().trim_end_matches(['/', '\\']);
    trimmed
        .chars()
        .map(|c| match c {
            '/' | '\\' | '.' | ':' => '-',
            other => other,
        })
        .collect()
}

/// Discover recent external (user-launched) Claude Code sessions for `workspace_path` read-only.
///
/// Inspects `~/.claude/projects/<encoded-cwd>/*.jsonl` newest-first (bounded to the newest 20 files)
/// without ever modifying session files.
pub fn discover_claude_external_sessions(
    projects_root: &Path,
    worker_id: &WorkerId,
    workspace_path: &str,
    max_sessions: usize,
) -> Result<Vec<ExternalSessionSummary>> {
    if max_sessions == 0 || !projects_root.is_dir() {
        return Ok(Vec::new());
    }

    let canon = fs::canonicalize(workspace_path)
        .unwrap_or_else(|_| PathBuf::from(workspace_path.trim()));
    let canon_str = canon.to_string_lossy().into_owned();

    let encoded_canon = encode_claude_project_dir_name(&canon_str);
    let encoded_raw = encode_claude_project_dir_name(workspace_path);

    let candidate_dir = if projects_root.join(&encoded_canon).is_dir() {
        projects_root.join(&encoded_canon)
    } else if projects_root.join(&encoded_raw).is_dir() {
        projects_root.join(&encoded_raw)
    } else {
        return Ok(Vec::new());
    };

    let Ok(read_dir) = fs::read_dir(&candidate_dir) else {
        return Ok(Vec::new());
    };

    let mut files: Vec<(std::time::SystemTime, PathBuf)> = read_dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .map(|p| {
            let mtime = p
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (mtime, p)
        })
        .collect();
    files.sort_by_key(|(m, _)| std::cmp::Reverse(*m));

    let mut out = Vec::new();
    for (_, path) in files.into_iter().take(20) {
        if out.len() >= max_sessions {
            break;
        }
        if let Ok(Some(summary)) = summarize_claude_session_file(&path, worker_id, &canon_str) {
            out.push(summary);
        }
    }
    Ok(out)
}

/// Summarize one Claude Code `.jsonl` session file read-only.
pub fn summarize_claude_session_file(
    path: &Path,
    worker_id: &WorkerId,
    fallback_cwd: &str,
) -> Result<Option<ExternalSessionSummary>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);

    let mut session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("claude-session")
        .to_string();
    let mut cwd = fallback_cwd.to_string();
    let mut model = DEFAULT_CLAUDE_MODEL.to_string();
    let mut cursor: u64 = 0;
    let mut updated_at: DateTime<Utc> = Utc::now();
    let mut turns: Vec<String> = Vec::new();

    for (line_idx, line) in reader.lines().enumerate() {
        let Ok(line) = line else {
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        cursor = (line_idx + 1) as u64;
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(sid) = val
            .get("sessionId")
            .or_else(|| val.get("session_id"))
            .and_then(|v| v.as_str())
            && !sid.trim().is_empty()
        {
            session_id = sid.to_string();
        }
        if let Some(raw_cwd) = val.get("cwd").and_then(|v| v.as_str())
            && !raw_cwd.trim().is_empty()
        {
            cwd = raw_cwd.trim().to_string();
        }
        if let Some(ts) = val.get("timestamp").and_then(|v| v.as_str())
            && let Ok(parsed) = DateTime::parse_from_rfc3339(ts)
        {
            updated_at = parsed.with_timezone(&Utc);
        }

        let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ev_type {
            "user" => {
                if let Some(msg) = val.get("message") {
                    let text = extract_claude_content_text(msg.get("content"));
                    if !text.is_empty() {
                        turns.push(format!("user: {}", truncate_line(&text, 160)));
                    }
                }
            }
            "assistant" => {
                if let Some(msg) = val.get("message") {
                    if let Some(m) = msg.get("model").and_then(|v| v.as_str())
                        && !m.trim().is_empty()
                    {
                        model = m.to_string();
                    }
                    let text = extract_claude_content_text(msg.get("content"));
                    if !text.is_empty() {
                        turns.push(format!("claude: {}", truncate_line(&text, 160)));
                    } else if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
                        for block in arr {
                            if block.get("type").and_then(|v| v.as_str()) == Some("tool_use")
                                && let Some(name) = block.get("name").and_then(|v| v.as_str())
                            {
                                turns.push(format!("tool: {name}"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if cursor == 0 {
        return Ok(None);
    }

    let recent_turns: Vec<String> = turns
        .into_iter()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let summary = if recent_turns.is_empty() {
        format!("External Claude session ({model}) in {cwd}")
    } else {
        recent_turns.join(" | ")
    };

    Ok(Some(ExternalSessionSummary {
        session_id,
        session_ref: path.to_string_lossy().into_owned(),
        worker_id: worker_id.clone(),
        harness_kind: HarnessKind::Claude,
        cwd,
        model,
        cursor,
        summary,
        recent_turns,
        updated_at,
    }))
}

fn extract_claude_content_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.trim().to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("text")
                && let Some(t) = item.get("text").and_then(|v| v.as_str())
            {
                let clean = t.trim();
                if !clean.is_empty() {
                    parts.push(clean.to_string());
                }
            }
        }
        return parts.join(" ");
    }
    String::new()
}
