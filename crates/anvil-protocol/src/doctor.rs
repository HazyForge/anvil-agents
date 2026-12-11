use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorSeverity {
    Pass,
    Warn,
    Fail,
}

impl DoctorSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorOverallStatus {
    Healthy,
    Degraded,
    Critical,
}

impl DoctorOverallStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheckDto {
    pub id: String,
    pub title: String,
    pub severity: DoctorSeverity,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterDoctorReport {
    pub overall_status: DoctorOverallStatus,
    pub passed: usize,
    pub warnings: usize,
    pub failures: usize,
    pub active_profile_id: String,
    pub state_epoch: u64,
    pub generated_at: DateTime<Utc>,
    pub checks: Vec<DoctorCheckDto>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientRequest, ClientRequestFrame, ClientResponsePayload, DaemonWireFrame};

    #[test]
    fn doctor_wire_roundtrip() {
        let request = ClientRequestFrame {
            request_id: "doctor-test".into(),
            idempotency_key: None,
            request: ClientRequest::GetClusterDoctor,
        };
        let encoded = serde_json::to_value(&request).unwrap();
        assert_eq!(encoded["op"], "get_cluster_doctor");
        assert_eq!(
            serde_json::from_value::<ClientRequestFrame>(encoded).unwrap(),
            request
        );

        let report = ClusterDoctorReport {
            overall_status: DoctorOverallStatus::Degraded,
            passed: 1,
            warnings: 1,
            failures: 0,
            active_profile_id: "default".into(),
            state_epoch: 7,
            generated_at: Utc::now(),
            checks: vec![
                DoctorCheckDto {
                    id: "cluster_leadership".into(),
                    title: "Cluster leadership".into(),
                    severity: DoctorSeverity::Pass,
                    summary: "Leader elected".into(),
                    node: None,
                    remediation: None,
                },
                DoctorCheckDto {
                    id: "disk_and_memory".into(),
                    title: "Disk and memory".into(),
                    severity: DoctorSeverity::Warn,
                    summary: "Low disk space".into(),
                    node: Some("replica".into()),
                    remediation: Some("Free disk space".into()),
                },
            ],
        };
        let response =
            DaemonWireFrame::ok("doctor-test", ClientResponsePayload::ClusterDoctor(report));
        let encoded = serde_json::to_value(&response).unwrap();
        assert_eq!(encoded["payload"]["kind"], "cluster_doctor");
        assert_eq!(encoded["payload"]["overall_status"], "degraded");
        assert_eq!(encoded["payload"]["checks"][1]["severity"], "warn");
        assert_eq!(
            serde_json::from_value::<DaemonWireFrame>(encoded).unwrap(),
            response
        );
    }
}
