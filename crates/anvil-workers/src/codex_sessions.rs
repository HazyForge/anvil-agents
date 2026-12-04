use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anvil_projects::{HarnessKind, WorkerId};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::error::Result;
use crate::pi_sessions::truncate_line;
use crate::types::ExternalSessionSummary;

/// Default local Codex session directory (`$CODEX_HOME/sessions` or `~/.codex/sessions`).
pub fn default_codex_sessions_root() -> Option<PathBuf> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME")
        && !codex_home.trim().is_empty()
    {
        return Some(PathBuf::from(codex_home.trim()).join("sessions"));
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".codex/sessions"))
}

/// Discover recent external (user-launched) Codex rollout sessions matching `workspace_path` read-only.
///
/// Walks `$CODEX_HOME/sessions/YYYY/MM/DD/*.jsonl` newest-first (bounded to the newest 60 files
/// so discovery stays sub-10ms) and extracts compact summaries without ever mutating session files.
pub fn discover_codex_external_sessions(
    sessions_root: &Path,
    worker_id: &WorkerId,
    workspace_path: &str,
    max_sessions: usize,
) -> Result<Vec<ExternalSessionSummary>> {
    if max_sessions == 0 || !sessions_root.is_dir() {
        return Ok(Vec::new());
    }

    let target_canon = fs::canonicalize(workspace_path)
        .unwrap_or_else(|_| PathBuf::from(workspace_path.trim()));
    let target_str = target_canon.to_string_lossy().into_owned();

    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    collect_jsonl_files(sessions_root, 0, &mut files);
    files.sort_by_key(|(m, _)| std::cmp::Reverse(*m));

    let mut out = Vec::new();
    for (_, path) in files.into_iter().take(60) {
        if out.len() >= max_sessions {
            break;
        }
        if let Ok(Some(summary)) =
            summarize_codex_session_file(&path, worker_id, &target_str)
        {
            out.push(summary);
        }
    }
    Ok(out)
}

fn collect_jsonl_files(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(std::time::SystemTime, PathBuf)>,
) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files(&p, depth + 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            out.push((mtime, p));
        }
    }
}

/// Summarize one external Codex rollout `.jsonl` file if its `session_meta.cwd` matches `target_cwd`.
pub fn summarize_codex_session_file(
    path: &Path,
    worker_id: &WorkerId,
    target_cwd: &str,
) -> Result<Option<ExternalSessionSummary>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);

    let mut session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("codex-session")
        .to_string();
    let mut cwd = String::new();
    let mut model = "gpt-6.2-sol".to_string();
    let mut cursor: u64 = 0;
    let mut updated_at: DateTime<Utc> = Utc::now();
    let mut turns: Vec<String> = Vec::new();
    let mut matched_cwd = false;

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

        if let Some(ts) = val.get("timestamp").and_then(|v| v.as_str())
            && let Ok(parsed) = DateTime::parse_from_rfc3339(ts)
        {
            updated_at = parsed.with_timezone(&Utc);
        }

        let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match ev_type {
            "session_meta" => {
                if let Some(payload) = val.get("payload") {
                    if let Some(id) = payload
                        .get("id")
                        .or_else(|| payload.get("session_id"))
                        .and_then(|v| v.as_str())
                        && !id.trim().is_empty()
                    {
                        session_id = id.to_string();
                    }
                    if let Some(m) = payload.get("model").and_then(|v| v.as_str())
                        && !m.trim().is_empty()
                    {
                        model = m.to_string();
                    }
                    if let Some(raw_cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                        let canon = fs::canonicalize(raw_cwd)
                            .unwrap_or_else(|_| PathBuf::from(raw_cwd.trim()));
                        cwd = canon.to_string_lossy().into_owned();
                        matched_cwd = cwd == target_cwd;
                    }
                }
                if !matched_cwd {
                    return Ok(None);
                }
            }
            "turn_context" => {
                if let Some(m) = val
                    .get("payload")
                    .and_then(|p| p.get("model"))
                    .and_then(|v| v.as_str())
                    && !m.trim().is_empty()
                {
                    model = m.to_string();
                }
            }
            "response_item" => {
                if let Some(payload) = val.get("payload") {
                    let ptype = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    if ptype == "message" {
                        let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
                        if matches!(role, "user" | "assistant") {
                            let text = extract_codex_content(payload.get("content"));
                            if !text.is_empty() {
                                let label = if role == "user" { "user" } else { "codex" };
                                turns.push(format!("{label}: {}", truncate_line(&text, 160)));
                            }
                        }
                    } else if ptype == "function_call"
                        && let Some(name) = payload.get("name").and_then(|v| v.as_str())
                    {
                        turns.push(format!("tool: {name}"));
                    }
                }
            }
            _ => {}
        }
    }

    if !matched_cwd {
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
        format!("External Codex session ({model}) in {cwd}")
    } else {
        recent_turns.join(" | ")
    };

    Ok(Some(ExternalSessionSummary {
        session_id,
        session_ref: path.to_string_lossy().into_owned(),
        worker_id: worker_id.clone(),
        harness_kind: HarnessKind::Codex,
        cwd,
        model,
        cursor,
        summary,
        recent_turns,
        updated_at,
    }))
}

fn extract_codex_content(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.trim().to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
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
