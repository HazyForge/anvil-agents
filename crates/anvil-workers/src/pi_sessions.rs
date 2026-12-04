use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anvil_projects::{HarnessKind, WorkerId};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::error::Result;
use crate::types::ExternalSessionSummary;

/// Maximum bytes read from the tail of a single external `pi` session JSONL file
/// so massive multi-megabyte transcripts never blow up memory or LLM context.
const TAIL_READ_MAX_BYTES: u64 = 128 * 1024;
const MAX_TURNS_IN_SUMMARY: usize = 8;

/// Encode a workspace path into `pi`'s canonical `~/.pi/agent/sessions/--<path>--` folder name.
///
/// Per `pi`'s session-format specification: strip leading `/` or `\\`, then replace `/`, `\\`, and `:` with `-`.
pub fn encode_pi_session_dir_name(workspace_path: &str) -> String {
    let trimmed = workspace_path.trim().trim_end_matches(['/', '\\']);
    let stripped = trimmed.trim_start_matches(['/', '\\']);
    let encoded: String = stripped
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{encoded}--")
}

/// Default root directory where `pi` stores user-launched sessions (`~/.pi/agent/sessions`).
pub fn default_pi_sessions_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".pi/agent/sessions"))
}

/// Discover recent external `pi` sessions for `workspace_path` under `sessions_root` (read-only).
pub fn discover_pi_external_sessions(
    sessions_root: &Path,
    worker_id: &WorkerId,
    workspace_path: &str,
    max_sessions: usize,
) -> Result<Vec<ExternalSessionSummary>> {
    let dir_name = encode_pi_session_dir_name(workspace_path);
    let session_dir = sessions_root.join(dir_name);
    if !session_dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&session_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((mtime, path));
    }

    // Newest modified sessions first.
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut out = Vec::new();
    for (mtime, path) in candidates.into_iter().take(max_sessions.max(1)) {
        if let Ok(summary) = summarize_pi_session_file(&path, worker_id, workspace_path, mtime) {
            out.push(summary);
        }
    }
    Ok(out)
}

/// Read-only compact summarization of one `pi` JSONL session file using bounded tail reading.
pub fn summarize_pi_session_file(
    path: &Path,
    worker_id: &WorkerId,
    fallback_cwd: &str,
    mtime: std::time::SystemTime,
) -> Result<ExternalSessionSummary> {
    let mut file = File::open(path)?;
    let total_len = file.metadata()?.len();

    // Read the first 4KB to extract the SessionHeader (`id`, `cwd`) if present.
    let mut head_buf = vec![0u8; total_len.min(4096) as usize];
    file.read_exact(&mut head_buf)?;
    let head_str = String::from_utf8_lossy(&head_buf);
    let first_line = head_str.split('\n').next().unwrap_or("");
    let header: Option<Value> = serde_json::from_str(first_line.trim()).ok();

    let session_id = header
        .as_ref()
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown-session")
                .to_string()
        });
    let cwd = header
        .as_ref()
        .and_then(|v| v.get("cwd"))
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_cwd)
        .to_string();

    // Seek to bounded tail so huge sessions stay fast & tiny.
    let tail_start = total_len.saturating_sub(TAIL_READ_MAX_BYTES);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail_bytes = Vec::new();
    file.read_to_end(&mut tail_bytes)?;
    let tail_str = String::from_utf8_lossy(&tail_bytes);

    let mut model = String::from("unknown");
    let mut turns: Vec<String> = Vec::new();
    let mut tools_used: Vec<String> = Vec::new();

    for (idx, raw_line) in tail_str.split('\n').enumerate() {
        // If we sought into the middle of a file, skip the potentially partial first line.
        if tail_start > 0 && idx == 0 {
            continue;
        }
        let line = raw_line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let entry_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if entry_type == "model_change"
            && let Some(mid) = val.get("modelId").and_then(|v| v.as_str())
        {
            let prov = val.get("provider").and_then(|v| v.as_str()).unwrap_or("");
            model = if prov.is_empty() {
                mid.to_string()
            } else {
                format!("{prov}/{mid}")
            };
        }
        if entry_type == "compaction"
            && let Some(sum) = val.get("summary").and_then(|v| v.as_str())
            && !sum.trim().is_empty()
        {
            turns.push(format!("[compaction] {}", truncate_line(sum, 220)));
        }
        if entry_type == "message"
            && let Some(msg) = val.get("message")
        {
            if let Some(m) = msg.get("model").and_then(|v| v.as_str())
                && !m.trim().is_empty()
            {
                let prov = msg.get("provider").and_then(|v| v.as_str()).unwrap_or("");
                model = if prov.is_empty() {
                    m.to_string()
                } else {
                    format!("{prov}/{m}")
                };
            }
            let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
            match role {
                "user" => {
                    let txt = extract_message_text(msg);
                    if !txt.is_empty() {
                        turns.push(format!("user: {}", truncate_line(&txt, 160)));
                    }
                }
                "assistant" => {
                    let txt = extract_message_text(msg);
                    let calls = extract_tool_call_names(msg);
                    for c in &calls {
                        if !tools_used.contains(c) {
                            tools_used.push(c.clone());
                        }
                    }
                    if !txt.is_empty() {
                        turns.push(format!("assistant: {}", truncate_line(&txt, 180)));
                    } else if !calls.is_empty() {
                        turns.push(format!("assistant tools: [{}]", calls.join(", ")));
                    }
                }
                _ => {}
            }
        }
    }

    let recent_turns: Vec<String> = turns
        .into_iter()
        .rev()
        .take(MAX_TURNS_IN_SUMMARY)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    let summary = if recent_turns.is_empty() {
        "Empty or system-only pi session.".to_string()
    } else {
        let mut s = recent_turns.join(" | ");
        if !tools_used.is_empty() {
            s.push_str(&format!(" (tools: {})", tools_used.join(", ")));
        }
        truncate_line(&s, 900)
    };

    let updated_at: DateTime<Utc> = DateTime::<Utc>::from(mtime);

    Ok(ExternalSessionSummary {
        session_id,
        session_ref: path.to_string_lossy().into_owned(),
        worker_id: worker_id.clone(),
        harness_kind: HarnessKind::Pi,
        cwd,
        model,
        cursor: total_len,
        summary,
        recent_turns,
        updated_at,
    })
}

pub fn extract_message_text(msg: &Value) -> String {
    let Some(content) = msg.get("content") else {
        return String::new();
    };
    if let Some(s) = content.as_str() {
        return s.trim().to_string();
    }
    if let Some(arr) = content.as_array() {
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|block| {
                if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                    block.get("text").and_then(|t| t.as_str())
                } else {
                    None
                }
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        return parts.join(" ");
    }
    String::new()
}

pub fn extract_tool_call_names(msg: &Value) -> Vec<String> {
    let Some(arr) = msg.get("content").and_then(|c| c.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|block| {
            let ty = block.get("type").and_then(|t| t.as_str())?;
            if ty == "toolCall" || ty == "tool_call" {
                block
                    .get("name")
                    .or_else(|| block.get("toolName"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            } else {
                None
            }
        })
        .collect()
}

pub fn truncate_line(input: &str, max_chars: usize) -> String {
    let clean: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}
