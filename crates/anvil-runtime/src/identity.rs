use std::path::Path;

use anvil_projects::WorkerId;
use anvil_protocol::{NodeId, NodeIdentity};
use chrono::Utc;

use crate::error::{Result, RuntimeError};

/// Load an existing persistent [`NodeIdentity`] from `<data_dir>/node.json`, or mint and persist
/// a fresh one on first launch. When `data_dir` is `None` (in-memory/test mode), mints an ephemeral
/// identity respecting any explicit overrides.
pub fn load_or_create_node_identity(
    data_dir: Option<&Path>,
    explicit_node_id: Option<&str>,
    explicit_label: Option<&str>,
) -> Result<NodeIdentity> {
    let default_label = explicit_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(detect_hostname);

    let Some(dir) = data_dir else {
        let node_id = explicit_node_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(NodeId::new)
            .unwrap_or_else(NodeId::generate);
        return Ok(NodeIdentity {
            node_id,
            label: default_label,
            created_at: Utc::now(),
        });
    };

    std::fs::create_dir_all(dir)?;
    let path = dir.join("node.json");
    if path.is_file() {
        let raw = std::fs::read_to_string(&path)?;
        let mut identity: NodeIdentity = serde_json::from_str(&raw).map_err(|e| {
            RuntimeError::Storage(format!("corrupt node identity {}: {e}", path.display()))
        })?;
        let mut updated = false;
        if let Some(ov_id) = explicit_node_id.map(str::trim).filter(|s| !s.is_empty())
            && identity.node_id.as_str() != ov_id
        {
            identity.node_id = NodeId::new(ov_id);
            updated = true;
        }
        if let Some(ov_label) = explicit_label.map(str::trim).filter(|s| !s.is_empty())
            && identity.label != ov_label
        {
            identity.label = ov_label.to_string();
            updated = true;
        }
        if updated {
            write_identity_atomic(&path, &identity)?;
        }
        return Ok(identity);
    }

    let node_id = explicit_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(NodeId::new)
        .unwrap_or_else(NodeId::generate);
    let identity = NodeIdentity {
        node_id,
        label: default_label,
        created_at: Utc::now(),
    };
    write_identity_atomic(&path, &identity)?;
    Ok(identity)
}

fn write_identity_atomic(path: &Path, identity: &NodeIdentity) -> Result<()> {
    let json = serde_json::to_vec_pretty(identity)?;
    anvil_protocol::atomic_write_file(path, &json)?;
    Ok(())
}

/// Convert a requested worker ID (or `None` / `"local"` alias) into a canonical persisted [`WorkerId`]
/// anchored to `self_node` so multi-host peers never collide under `"local"`.
pub fn resolve_workspace_worker_id(raw: Option<&str>, self_node: &NodeId) -> WorkerId {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => WorkerId::new(self_node.as_str()),
        Some(w) if w.eq_ignore_ascii_case("local") => WorkerId::new(self_node.as_str()),
        Some(w) => WorkerId::new(w),
    }
}

fn detect_hostname() -> String {
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return h.trim().to_string();
    }
    if let Ok(raw) = std::fs::read_to_string("/etc/hostname")
        && !raw.trim().is_empty()
    {
        return raw.trim().to_string();
    }
    "anvil-host".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase3_m6_corrupt_node_json_fails_closed_without_overwriting() {
        let dir = std::env::temp_dir().join(format!(
            "anvil-identity-corrupt-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("node.json");
        std::fs::write(&path, b"{corrupt-node-identity").unwrap();

        let err = load_or_create_node_identity(Some(&dir), None, None).unwrap_err();
        assert!(
            err.to_string().contains("corrupt node identity"),
            "M6: corrupt node.json must fail closed, got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{corrupt-node-identity",
            "M6: corrupt node.json must never be overwritten"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
