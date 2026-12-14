use anvil_tools::ComposableContext;
use serde::{Deserialize, Serialize};

use super::agent_profile::{AgentProfile, ScheduledTask};
use super::id::{ProjectId, WorkItemId};
use super::project::Project;
use super::work_item::{SteeringNote, WorkItem, WorkReviewStatus, WorkVerificationEvidence};
use super::worker::{ProjectProperties, StackLease, TrackedThread};

/// Observable events emitted whenever global project metadata, stacks, properties, leases, threads, or KB docs change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ProjectEvent {
    ProjectUpserted {
        project: Project,
    },
    ProjectSummaryUpdated {
        project_id: ProjectId,
        summary: String,
    },
    ProjectPropertiesUpdated {
        project_id: ProjectId,
        properties: ProjectProperties,
    },
    LeaseUpdated {
        lease: StackLease,
    },
    ThreadUpdated {
        thread: TrackedThread,
    },
    WorkQueued {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    WorkActivated {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    WorkProgressUpdated {
        project_id: ProjectId,
        work_item_id: WorkItemId,
        progress: String,
    },
    WorkSteered {
        project_id: ProjectId,
        work_item_id: WorkItemId,
        note: SteeringNote,
    },
    WorkAmended {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    WorkCompleted {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    WorkCancelled {
        project_id: ProjectId,
        work_item: WorkItem,
        reason: String,
    },
    WorkFailed {
        project_id: ProjectId,
        work_item: WorkItem,
        error: String,
    },
    WorkReopened {
        project_id: ProjectId,
        work_item: WorkItem,
        reason: String,
    },
    WorkEvidenceRecorded {
        project_id: ProjectId,
        work_item_id: WorkItemId,
        evidence: WorkVerificationEvidence,
    },
    WorkReviewUpdated {
        project_id: ProjectId,
        work_item_id: WorkItemId,
        review_status: WorkReviewStatus,
        note: Option<String>,
    },
    WorkAssignmentUpdated {
        project_id: ProjectId,
        work_item: WorkItem,
    },
    KbUpdated {
        project_id: ProjectId,
        slug: String,
    },
    AgentProfileChanged {
        profile: AgentProfile,
        action: String,
    },
    ScheduledTaskChanged {
        task: ScheduledTask,
        action: String,
    },
    ComposableContextChanged {
        context: ComposableContext,
        action: String,
    },
}
