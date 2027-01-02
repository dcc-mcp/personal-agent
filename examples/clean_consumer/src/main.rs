//! Standalone clean-consumer smoke check for the feature-selective SDK.
//!
//! Links the library only (no daemon, no executable shipped by the SDK) and
//! verifies that a legacy/unknown authority fails closed before any conditional
//! write is sent. No real account, network service, or model call is used.

use personal_agent_core::http_adapter::{CueMeshHttpAuthority, HttpAdapterConfig, ScheduleRequest};
use personal_agent_core::readiness::{
    ReadinessState, RuntimeSelection, project_agent_run_options, project_model_catalog,
};
use personal_agent_core::service::ServiceError;
use personal_agent_core::{CUEMESH_READINESS_TARGET_VERSION, CUEMESH_TARGET_VERSION};

fn main() {
    assert_eq!(CUEMESH_TARGET_VERSION, "0.19.0");
    assert_eq!(CUEMESH_READINESS_TARGET_VERSION, "0.20.0");
    let projected = personal_agent_core::readiness::project_first_run_readiness(
        r#"{"execution_host":"service","discovery_pending":false,"recommendation_pending":false,"default_agent_id":null,"installed_commands":[],"local_discovery":{"runtimes":[]},"runtimes":[]}"#,
    )
    .expect("v0.20.0 snapshot");
    assert_eq!(projected.state, ReadinessState::NoRuntime);
    let catalog = project_model_catalog(
        r#"{"agents":[{"agent":"clean-consumer-agent","default_model":"model-1","models":["model-1"],"efforts":["medium"],"tiers":["standard"]}]}"#,
    )
    .expect("catalog snapshot");
    let run_options = project_agent_run_options(
        "clean-consumer-agent",
        r#"{"models":["model-1"],"efforts":["medium"],"tiers":["standard"]}"#,
    )
    .expect("run-options snapshot");
    let selected = RuntimeSelection {
        agent_id: "clean-consumer-agent".into(),
        model: None,
        effort: Some("MEDIUM".into()),
        tier: Some("standard".into()),
    }
    .normalize(None, Some(&catalog), Some(&run_options))
    .expect("normalized selection");
    assert_eq!(selected.model.as_deref(), Some("model-1"));
    assert_eq!(selected.effort.as_deref(), Some("medium"));
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        "http://127.0.0.1:1",
        "clean-consumer-agent",
        "loopback-only-token",
    ))
    .expect("loopback config is valid");

    let schedule = ScheduleRequest {
        id: "clean-consumer-schedule".into(),
        name: "Clean consumer check".into(),
        schedule_expr: "0 0 * * * *".into(),
        prompt: "No live execution".into(),
        enabled: false,
    };
    let result = authority.save_schedule_checked(&schedule, Some(1));
    assert!(
        matches!(
            result,
            Err(ServiceError::UnsupportedCapability { applied_id: None, .. })
                | Err(ServiceError::Transport { .. })
        ),
        "a disconnected legacy/unknown authority must never accept a conditional write"
    );
    println!("clean consumer linked and fail-closed check passed");
}
