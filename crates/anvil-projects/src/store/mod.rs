pub mod memory;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod sqlite;

pub use memory::InMemoryProjectStore;
#[cfg(feature = "postgres")]
pub use postgres::PostgresProjectStore;
pub use sqlite::SqliteProjectStore;

use crate::error::{ProjectError, Result};
use crate::types::{WorkItem, WorkItemId, WorkItemStatus};
use std::collections::{BTreeMap, HashSet};

/// The snapshot protocol transports one opaque string per project. Legacy signatures
/// have no owner, so only the first matching listener may inherit one.
fn claim_signature(raw: Option<String>, profile: &str, signature: &str) -> Result<(String, bool)> {
    let mut profiles = BTreeMap::<String, String>::new();
    if let Some(raw) = raw {
        if raw.starts_with('{') {
            profiles = serde_json::from_str(&raw)?;
        } else {
            let mut legacy: Vec<_> = raw.split(',').map(|id| format!("{id}#0")).collect();
            legacy.sort_unstable();
            if raw == signature || legacy.join(",") == signature {
                profiles.insert(profile.to_owned(), signature.to_owned());
            }
        }
    }
    let previous = profiles.insert(profile.to_owned(), signature.to_owned());
    Ok((
        serde_json::to_string(&profiles)?,
        previous.as_deref() != Some(signature),
    ))
}

fn validate_dependencies(
    items: &[WorkItem],
    target: &WorkItemId,
    deps: &[WorkItemId],
) -> Result<()> {
    let by_id: std::collections::HashMap<_, _> = items.iter().map(|w| (&w.id, w)).collect();
    let mut pending = deps.to_vec();
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        if id == *target {
            return Err(ProjectError::InvalidTransition(format!(
                "dependency cycle through {id}"
            )));
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        let dep = by_id
            .get(&id)
            .ok_or_else(|| ProjectError::InvalidInput(format!("missing dependency {id}")))?;
        match dep.status {
            WorkItemStatus::Failed | WorkItemStatus::Cancelled => {
                return Err(ProjectError::InvalidTransition(format!(
                    "dependency {id} is {}",
                    dep.status.as_str()
                )));
            }
            WorkItemStatus::Completed if deps.contains(&id) => {
                return Err(ProjectError::InvalidTransition(format!(
                    "dependency {id} already completed"
                )));
            }
            WorkItemStatus::Completed => {}
            _ => pending.extend(dep.depends_on.iter().cloned()),
        }
    }
    Ok(())
}

fn validate_remap(
    items: &[WorkItem],
    changes: &[(WorkItem, WorkItem)],
    replacement: &WorkItemId,
) -> Result<()> {
    let target = &changes[0].0.id;
    if !items
        .iter()
        .any(|w| w.id == *replacement && w.status.is_open())
    {
        return Err(ProjectError::InvalidTransition(format!(
            "replacement {replacement} must be open"
        )));
    }
    validate_dependencies(items, target, std::slice::from_ref(replacement))?;
    for dep in items
        .iter()
        .filter(|w| w.status.is_open() && w.depends_on.contains(target))
    {
        if !changes
            .iter()
            .any(|(old, new)| old.id == dep.id && !new.depends_on.contains(target))
        {
            return Err(ProjectError::InvalidTransition(
                "dependent set changed during cancellation".into(),
            ));
        }
    }
    Ok(())
}

fn validate_claim(
    before: &WorkItem,
    after: &WorkItem,
    state: &str,
    access: &str,
    claims: &str,
) -> Result<()> {
    let ids: Vec<WorkItemId> = serde_json::from_str(claims)?;
    if !ids.contains(&before.id)
        && !(ids.is_empty()
            && access == "read_write"
            && (state == "fenced" || before.status == WorkItemStatus::Active))
    {
        return Ok(());
    }
    if state == "fenced"
        || (access == "read_write"
            && before.status != after.status
            && after.status != WorkItemStatus::Active)
    {
        return Err(ProjectError::InvalidTransition(format!(
            "work item {} protected by {state} lease; settle or release it first",
            before.id
        )));
    }
    Ok(())
}

/// Recheck readiness under the project lock, after dispatch preflight.
fn validate_activation(items: &[WorkItem], item: &WorkItem) -> Result<()> {
    for dep in &item.depends_on {
        if !items
            .iter()
            .any(|w| w.id == *dep && w.status == WorkItemStatus::Completed)
        {
            return Err(ProjectError::InvalidTransition(format!(
                "cannot activate {} before dependency {dep} completes",
                item.id
            )));
        }
    }
    Ok(())
}
