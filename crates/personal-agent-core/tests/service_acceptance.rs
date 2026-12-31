//! Disposable fixture acceptance tests for the minimal personal-agent slice.
//!
//! `FixtureAuthority` lives strictly in this integration test to simulate
//! CueMesh's authoritative contract without introducing a second runtime.
#![cfg(feature = "service")]

use std::collections::{BTreeMap, BTreeSet};

use personal_agent_core::CUEMESH_TARGET_VERSION;
use personal_agent_core::adapters::{CliClientAdapter, PanelClientAdapter, SurfaceClient};
use personal_agent_core::policy::{Decision, Goal, Trigger};
use personal_agent_core::projection::{TaskPhase, UpstreamReferences};
use personal_agent_core::service::{
    DelegationRecord, DelegationRequest, PersonalAgentService, ServiceError, SessionSnapshot,
    TriggerResult, UpstreamAuthority,
};

#[derive(Default)]
struct FixtureAuthority {
    allowed_scopes: BTreeSet<String>,
    by_idempotency: BTreeMap<(String, String), String>,
    tasks: BTreeMap<String, DelegationRecord>,
    events: Vec<DelegationRecord>,
    next_task_num: u64,
    next_seq: u64,
    dispatch_count: u64,
}

impl FixtureAuthority {
    fn allowing(scopes: &[&str]) -> Self {
        Self {
            allowed_scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            ..Self::default()
        }
    }

    fn push_event(&mut self, mut record: DelegationRecord) -> DelegationRecord {
        self.next_seq += 1;
        record.seq = self.next_seq;
        let task_id = record
            .refs
            .task
            .clone()
            .expect("fixture delegation always carries upstream task id");
        self.tasks.insert(task_id, record.clone());
        self.events.push(record.clone());
        record
    }
}

impl UpstreamAuthority for FixtureAuthority {
    fn submit_delegation(
        &mut self,
        request: &DelegationRequest,
    ) -> Result<DelegationRecord, ServiceError> {
        if !self.allowed_scopes.contains(&request.scope) {
            return Err(ServiceError::PermissionDenied {
                scope: request.scope.clone(),
                reason: "scope not granted by fixture authority".into(),
            });
        }

        let key = (request.session_id.clone(), request.idempotency_key.clone());
        if let Some(existing_task_id) = self.by_idempotency.get(&key) {
            return self.tasks.get(existing_task_id).cloned().ok_or_else(|| {
                ServiceError::TaskNotFound {
                    task_id: existing_task_id.clone(),
                }
            });
        }

        self.next_task_num += 1;
        self.dispatch_count += 1;
        let task_id = format!("task-{}", self.next_task_num);
        let record = DelegationRecord {
            refs: UpstreamReferences {
                goal: request.goal_id.clone(),
                session: request.session_id.clone(),
                task: Some(task_id.clone()),
                receipt: None,
            },
            user_task_id: None,
            parent_run_id: request.parent_run_id.clone(),
            child_run_id: None,
            phase: TaskPhase::Delegated,
            idempotency_key: request.idempotency_key.clone(),
            scope: request.scope.clone(),
            seq: 0,
        };
        self.by_idempotency.insert(key, task_id);
        Ok(self.push_event(record))
    }

    fn verify_result(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        let mut record =
            self.tasks
                .get(task_id)
                .cloned()
                .ok_or_else(|| ServiceError::TaskNotFound {
                    task_id: task_id.to_string(),
                })?;
        if record.phase != TaskPhase::Delegated {
            return Err(ServiceError::InvalidTransition {
                from: record.phase,
                to: TaskPhase::Verified,
            });
        }
        record.phase = TaskPhase::Verified;
        record.refs.receipt = Some(format!("rcpt-{task_id}"));
        Ok(self.push_event(record))
    }

    fn cancel_task(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        let mut record =
            self.tasks
                .get(task_id)
                .cloned()
                .ok_or_else(|| ServiceError::TaskNotFound {
                    task_id: task_id.to_string(),
                })?;
        if record.phase != TaskPhase::Delegated {
            return Err(ServiceError::InvalidTransition {
                from: record.phase,
                to: TaskPhase::Cancelled,
            });
        }
        record.phase = TaskPhase::Cancelled;
        Ok(self.push_event(record))
    }

    fn snapshot_session(&self, session_id: &str) -> Result<SessionSnapshot, ServiceError> {
        let records: Vec<DelegationRecord> = self
            .tasks
            .values()
            .filter(|r| r.refs.session == session_id)
            .cloned()
            .collect();
        if records.is_empty() {
            return Err(ServiceError::SessionNotFound {
                session_id: session_id.to_string(),
            });
        }
        let latest_seq = records.iter().map(|r| r.seq).max().unwrap_or(0);
        Ok(SessionSnapshot {
            session_id: session_id.to_string(),
            records,
            latest_seq,
        })
    }

    fn events_since(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        let has_session = self.events.iter().any(|r| r.refs.session == session_id);
        if !has_session {
            return Err(ServiceError::SessionNotFound {
                session_id: session_id.to_string(),
            });
        }
        Ok(self
            .events
            .iter()
            .filter(|r| r.refs.session == session_id && r.seq > after_seq)
            .cloned()
            .collect())
    }
}

fn fixture_goal() -> Goal {
    Goal {
        id: "goal-daily-brief".into(),
        scope: "calendar.read".into(),
        active: true,
        allow_proactive: true,
    }
}

fn fixture_trigger(idempotency_key: &str) -> Trigger {
    Trigger {
        id: "trig-morning".into(),
        goal_id: "goal-daily-brief".into(),
        idempotency_key: idempotency_key.into(),
        requested_scope: "calendar.read".into(),
        actionable: true,
    }
}

#[test]
fn goal_to_verified_result_shared_by_two_client_adapters() {
    assert_eq!(CUEMESH_TARGET_VERSION, "0.19.0");
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    let delegated = service
        .handle_trigger(&fixture_goal(), "sess-1", &fixture_trigger("idem-1"))
        .expect("delegation succeeds");
    let task_id = match delegated {
        TriggerResult::Delegated { outcome, record } => {
            assert_eq!(outcome.decision, Decision::ProposeDelegation);
            assert_eq!(record.phase, TaskPhase::Delegated);
            record.refs.task.expect("task id issued upstream")
        }
        other => panic!("expected delegation, got {other:?}"),
    };

    let verified = service.verify(&task_id).expect("verify succeeds");
    assert_eq!(verified.phase, TaskPhase::Verified);
    assert_eq!(verified.refs.receipt.as_deref(), Some("rcpt-task-1"));

    assert_eq!(cli.reconnect(&service, "sess-1").expect("cli sync"), 2);
    assert_eq!(panel.reconnect(&service, "sess-1").expect("panel sync"), 2);

    let cli_view = cli.current_projection().expect("cli projection");
    let panel_view = panel.current_projection().expect("panel projection");
    assert_eq!(cli.surface_name(), "cli");
    assert_eq!(panel.surface_name(), "panel");
    assert!(cli_view.shares_identities_with(panel_view));
    assert_eq!(cli_view.phase, TaskPhase::Verified);
    assert_eq!(panel_view.phase, TaskPhase::Verified);
    assert_eq!(service.authority().dispatch_count, 1);
}

#[test]
fn quiet_no_action_never_dispatches() {
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);

    let mut quiet_trigger = fixture_trigger("idem-quiet");
    quiet_trigger.actionable = false;

    let result = service
        .handle_trigger(&fixture_goal(), "sess-quiet", &quiet_trigger)
        .expect("quiet outcome succeeds");
    match result {
        TriggerResult::NoAction { outcome } => {
            assert_eq!(outcome.decision, Decision::NoAction);
            assert_eq!(outcome.reason, "trigger_not_actionable");
        }
        other => panic!("expected NoAction, got {other:?}"),
    }
    assert_eq!(service.authority().dispatch_count, 0);
    assert_eq!(
        service.sync_session("sess-quiet"),
        Err(ServiceError::SessionNotFound {
            session_id: "sess-quiet".into()
        })
    );
}

#[test]
fn permission_denial_fails_closed() {
    let authority = FixtureAuthority::allowing(&["notes.read"]);
    let mut service = PersonalAgentService::new(authority);
    let cli = CliClientAdapter::new();

    let err = service
        .handle_trigger(
            &fixture_goal(),
            "sess-denied",
            &fixture_trigger("idem-deny"),
        )
        .expect_err("scope not granted upstream");
    assert_eq!(
        err,
        ServiceError::PermissionDenied {
            scope: "calendar.read".into(),
            reason: "scope not granted by fixture authority".into(),
        }
    );
    assert_eq!(service.authority().dispatch_count, 0);
    assert!(cli.current_projection().is_none());
}

#[test]
fn cancellation_prevents_late_verification() {
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    let delegated = service
        .handle_trigger(
            &fixture_goal(),
            "sess-cancel",
            &fixture_trigger("idem-cancel"),
        )
        .expect("delegation succeeds");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => record.refs.task.unwrap(),
        other => panic!("expected delegation, got {other:?}"),
    };

    let cancelled = service.cancel(&task_id).expect("cancel succeeds");
    assert_eq!(cancelled.phase, TaskPhase::Cancelled);
    assert_eq!(
        service.verify(&task_id),
        Err(ServiceError::InvalidTransition {
            from: TaskPhase::Cancelled,
            to: TaskPhase::Verified,
        })
    );

    cli.reconnect(&service, "sess-cancel").expect("cli sync");
    panel
        .reconnect(&service, "sess-cancel")
        .expect("panel sync");
    let cli_view = cli.current_projection().unwrap();
    let panel_view = panel.current_projection().unwrap();
    assert!(cli_view.shares_identities_with(panel_view));
    assert_eq!(cli_view.phase, TaskPhase::Cancelled);
    assert!(cli_view.refs.receipt.is_none());
}

#[test]
fn reconnection_replays_without_duplicate_dispatch() {
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    let delegated = service
        .handle_trigger(
            &fixture_goal(),
            "sess-reconnect",
            &fixture_trigger("idem-rc"),
        )
        .expect("delegation succeeds");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => record.refs.task.unwrap(),
        other => panic!("expected delegation, got {other:?}"),
    };

    assert_eq!(panel.reconnect(&service, "sess-reconnect").unwrap(), 1);
    assert_eq!(panel.last_seq(), 1);
    panel.disconnect();
    assert!(!panel.is_connected());

    service
        .verify(&task_id)
        .expect("verify while panel offline");
    assert_eq!(cli.reconnect(&service, "sess-reconnect").unwrap(), 2);

    // Panel replays only the missed verification update.
    assert_eq!(panel.reconnect(&service, "sess-reconnect").unwrap(), 1);
    assert!(panel.is_connected());
    assert_eq!(panel.observed_updates().len(), 2);
    assert!(
        cli.current_projection()
            .unwrap()
            .shares_identities_with(panel.current_projection().unwrap())
    );
    assert_eq!(service.authority().dispatch_count, 1);
}

#[test]
fn duplicate_trigger_delivery_is_idempotent() {
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);

    let first = service
        .handle_trigger(&fixture_goal(), "sess-idem", &fixture_trigger("idem-same"))
        .expect("first delegation");
    let second = service
        .handle_trigger(&fixture_goal(), "sess-idem", &fixture_trigger("idem-same"))
        .expect("duplicate delivery returns existing record");

    let (first_rec, second_rec) = match (first, second) {
        (
            TriggerResult::Delegated { record: r1, .. },
            TriggerResult::Delegated { record: r2, .. },
        ) => (r1, r2),
        other => panic!("expected delegated pair, got {other:?}"),
    };
    assert_eq!(first_rec.refs, second_rec.refs);
    assert_eq!(first_rec.seq, second_rec.seq);
    assert_eq!(service.authority().dispatch_count, 1);
}

#[test]
fn empty_boundary_fields_are_rejected() {
    let authority = FixtureAuthority::allowing(&["calendar.read"]);
    let mut service = PersonalAgentService::new(authority);
    let err = service
        .handle_trigger(&fixture_goal(), "  ", &fixture_trigger("idem-empty"))
        .expect_err("blank session id rejected");
    assert_eq!(err, ServiceError::EmptyField("session_id"));
}
