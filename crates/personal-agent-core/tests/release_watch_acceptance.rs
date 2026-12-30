//! Bounded product SDK acceptance tests for a disposable release-watch goal.
//!
//! `ReleaseWatchAuthority` lives strictly in this integration test and models
//! CueMesh-owned revisioned goal state, inbox notifications, semantic evidence
//! deduplication, and replay cursors without introducing a new scheduler/store
//! or contacting any paid model, real account, or live external service.
#![cfg(feature = "service")]

use std::collections::{BTreeMap, BTreeSet};

use personal_agent_core::adapters::{CliClientAdapter, PanelClientAdapter, SurfaceClient};
use personal_agent_core::policy::{
    Decision, Goal, ReleaseWatchEvidence, RevisionedGoal, RevisionedTrigger, Trigger,
    semantic_evidence_key,
};
use personal_agent_core::projection::{TaskPhase, UpstreamReferences};
use personal_agent_core::service::{
    DelegationRecord, DelegationRequest, PersonalAgentService, ServiceError, SessionSnapshot,
    TriggerResult, UpstreamAuthority,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct GoalNotification {
    goal_id: String,
    goal_revision: u64,
    task_id: String,
    receipt: String,
    semantic_key: String,
}

#[derive(Default)]
struct ReleaseWatchAuthority {
    allowed_scopes: BTreeSet<String>,
    goal: Option<RevisionedGoal>,
    by_idempotency: BTreeMap<(String, String), String>,
    by_semantic_key: BTreeMap<String, String>,
    tasks: BTreeMap<String, DelegationRecord>,
    task_revisions: BTreeMap<String, u64>,
    events: Vec<DelegationRecord>,
    notifications: Vec<GoalNotification>,
    seen_incomplete_checks: BTreeSet<String>,
    next_task_num: u64,
    next_seq: u64,
    dispatch_count: u64,
}

impl ReleaseWatchAuthority {
    fn new(goal: RevisionedGoal, scopes: &[&str]) -> Self {
        Self {
            allowed_scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            goal: Some(goal),
            ..Self::default()
        }
    }

    fn current_goal(&self) -> &RevisionedGoal {
        self.goal.as_ref().expect("fixture goal configured")
    }

    /// Second surface amends scope/content and advances authoritative revision.
    fn amend_goal_from_surface(&mut self, scope: &str) -> RevisionedGoal {
        let goal = self.goal.as_mut().expect("fixture goal configured");
        goal.goal.scope = scope.to_string();
        goal.revision += 1;
        goal.clone()
    }

    /// Second surface pauses the goal and advances authoritative revision.
    fn pause_goal_from_surface(&mut self) -> RevisionedGoal {
        let goal = self.goal.as_mut().expect("fixture goal configured");
        goal.goal.active = false;
        goal.revision += 1;
        goal.clone()
    }

    /// Record a suppressed/collapsed incomplete wake check using its semantic key.
    fn record_semantic_check(&mut self, semantic_key: &str) -> bool {
        self.seen_incomplete_checks.insert(semantic_key.to_string())
    }

    /// Verify a task only if its originating goal revision is still current and
    /// active; historical receipts created under an older revision stay intact.
    fn verify_for_revision(
        &mut self,
        task_id: &str,
        expected_revision: u64,
        semantic_key: &str,
    ) -> Result<Option<GoalNotification>, ServiceError> {
        let goal = self.current_goal().clone();
        if !goal.goal.active || expected_revision != goal.revision {
            return Ok(None);
        }
        let recorded_rev = self.task_revisions.get(task_id).copied();
        if recorded_rev != Some(goal.revision) {
            return Ok(None);
        }
        let record = self.verify_result(task_id)?;
        let receipt = record
            .refs
            .receipt
            .clone()
            .expect("verified record always carries receipt");
        if self
            .notifications
            .iter()
            .any(|n| n.semantic_key == semantic_key)
        {
            return Ok(None);
        }
        let notification = GoalNotification {
            goal_id: record.refs.goal.clone(),
            goal_revision: goal.revision,
            task_id: task_id.to_string(),
            receipt,
            semantic_key: semantic_key.to_string(),
        };
        self.notifications.push(notification.clone());
        Ok(Some(notification))
    }

    fn push_event(&mut self, mut record: DelegationRecord) -> DelegationRecord {
        self.next_seq += 1;
        record.seq = self.next_seq;
        let task_id = record
            .refs
            .task
            .clone()
            .expect("fixture delegation carries task id");
        self.tasks.insert(task_id, record.clone());
        self.events.push(record.clone());
        record
    }
}

impl UpstreamAuthority for ReleaseWatchAuthority {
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

        if let Some(ctx) = request.context.as_deref()
            && let Some(existing_task_id) = self.by_semantic_key.get(ctx)
        {
            return self.tasks.get(existing_task_id).cloned().ok_or_else(|| {
                ServiceError::TaskNotFound {
                    task_id: existing_task_id.clone(),
                }
            });
        }

        let rev = self.current_goal().revision;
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
            user_task_id: Some(format!("ut-{}", self.next_task_num)),
            parent_run_id: request.parent_run_id.clone(),
            child_run_id: None,
            phase: TaskPhase::Delegated,
            idempotency_key: request.idempotency_key.clone(),
            scope: request.scope.clone(),
            seq: 0,
        };
        self.by_idempotency.insert(key, task_id.clone());
        if let Some(ctx) = request.context.as_deref() {
            self.by_semantic_key
                .insert(ctx.to_string(), task_id.clone());
        }
        self.task_revisions.insert(task_id, rev);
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
        if record.phase == TaskPhase::Verified {
            return Ok(record);
        }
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

fn release_watch_goal(revision: u64) -> RevisionedGoal {
    RevisionedGoal {
        goal: Goal {
            id: "goal-release-watch".into(),
            scope: "release.watch".into(),
            active: true,
            allow_proactive: true,
        },
        revision,
    }
}

fn wake_trigger(
    wake_id: &str,
    idem_key: &str,
    target_revision: u64,
    evidence: ReleaseWatchEvidence,
) -> RevisionedTrigger {
    RevisionedTrigger {
        trigger: Trigger {
            id: wake_id.into(),
            goal_id: "goal-release-watch".into(),
            idempotency_key: idem_key.into(),
            requested_scope: "release.watch".into(),
            // Deliberately set actionable=true so policy must verify evidence itself.
            actionable: true,
        },
        target_revision,
        evidence: Some(evidence),
    }
}

#[test]
fn incomplete_and_duplicate_wakes_stay_quiet_until_exact_wheel_and_registry_verify() {
    let goal = release_watch_goal(1);
    let authority = ReleaseWatchAuthority::new(goal.clone(), &["release.watch"]);
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    let wf_only = ReleaseWatchEvidence {
        release_ref: "dcc-mcp/example@v0.2.0".into(),
        workflow_green: true,
        tag_present: false,
        github_wheel_verified: false,
        registry_listed: false,
    };
    let tag_only = ReleaseWatchEvidence {
        release_ref: "dcc-mcp/example@v0.2.0".into(),
        workflow_green: false,
        tag_present: true,
        github_wheel_verified: false,
        registry_listed: false,
    };
    let verified = ReleaseWatchEvidence {
        release_ref: "dcc-mcp/example@v0.2.0".into(),
        workflow_green: true,
        tag_present: true,
        github_wheel_verified: true,
        registry_listed: true,
    };

    // Two distinct wake IDs carrying identical incomplete workflow-green evidence stay quiet
    // and collapse to one semantic check entry.
    for (wake, idem) in [("wake-wf-1", "idem-wf-1"), ("wake-wf-2", "idem-wf-2")] {
        let trig = wake_trigger(wake, idem, 1, wf_only.clone());
        let sem_key = semantic_evidence_key(&goal, &trig).expect("semantic key");
        let res = service
            .handle_revisioned_trigger(&goal, "sess-rw", &trig, Some("Check release status"))
            .expect("evaluate wf-only");
        assert!(
            matches!(res, TriggerResult::NoAction { outcome } if outcome.reason == "incomplete_release_evidence")
        );
        // Collapse duplicate outstanding check on the authority side.
        let _ = service.authority_mut().record_semantic_check(&sem_key);
    }
    assert_eq!(service.authority().seen_incomplete_checks.len(), 1);

    // Tag-only wake also stays quiet.
    let tag_trig = wake_trigger("wake-tag-1", "idem-tag-1", 1, tag_only);
    let tag_res = service
        .handle_revisioned_trigger(&goal, "sess-rw", &tag_trig, Some("Check release status"))
        .expect("evaluate tag-only");
    assert!(
        matches!(tag_res, TriggerResult::NoAction { outcome } if outcome.reason == "incomplete_release_evidence")
    );
    assert_eq!(service.authority().dispatch_count, 0);
    assert!(service.authority().notifications.is_empty());

    // Only exact verified GitHub wheel artifact + registry listing dispatches and notifies once.
    let ok_trig = wake_trigger("wake-ok-1", "idem-ok-1", 1, verified.clone());
    let ok_key = semantic_evidence_key(&goal, &ok_trig).expect("semantic key");
    let delegated = service
        .handle_revisioned_trigger(&goal, "sess-rw", &ok_trig, Some("Verify published release"))
        .expect("verified release delegates");
    let task_id = match delegated {
        TriggerResult::Delegated { outcome, record } => {
            assert_eq!(outcome.decision, Decision::ProposeDelegation);
            record.refs.task.expect("task id")
        }
        other => panic!("expected delegation, got {other:?}"),
    };

    let notif = service
        .authority_mut()
        .verify_for_revision(&task_id, 1, &ok_key)
        .expect("verify ok")
        .expect("emits one notification");
    assert_eq!(notif.receipt, "rcpt-task-1");

    // Replay with a distinct wake ID carrying the same verified evidence produces no duplicate.
    let replay_trig = wake_trigger("wake-ok-2", "idem-ok-2", 1, verified);
    let replayed = service
        .handle_revisioned_trigger(
            &goal,
            "sess-rw",
            &replay_trig,
            Some("Verify published release"),
        )
        .expect("replayed release is idempotent");
    match replayed {
        TriggerResult::Delegated { record, .. } => {
            assert_eq!(record.refs.task.as_deref(), Some(task_id.as_str()));
            assert_eq!(record.refs.receipt.as_deref(), Some("rcpt-task-1"));
        }
        other => panic!("expected idempotent delegation, got {other:?}"),
    }
    let replay_notif = service
        .authority_mut()
        .verify_for_revision(&task_id, 1, &ok_key)
        .expect("replay verify");
    assert!(replay_notif.is_none());

    assert_eq!(service.authority().dispatch_count, 1);
    assert_eq!(service.authority().notifications.len(), 1);

    // Positive receipt is visible identically on both surfaces and replay adds zero duplicates.
    assert_eq!(cli.reconnect(&service, "sess-rw").unwrap(), 2);
    assert_eq!(panel.reconnect(&service, "sess-rw").unwrap(), 2);
    let cli_view = cli.current_projection().unwrap();
    let panel_view = panel.current_projection().unwrap();
    assert!(cli_view.shares_identities_with(panel_view));
    assert_eq!(cli_view.phase, TaskPhase::Verified);
    assert_eq!(cli_view.refs.receipt.as_deref(), Some("rcpt-task-1"));
    assert_eq!(cli.reconnect(&service, "sess-rw").unwrap(), 0);
    assert_eq!(panel.reconnect(&service, "sess-rw").unwrap(), 0);
}

#[test]
fn second_surface_revision_or_pause_blocks_stale_followup_while_preserving_history() {
    let goal_r1 = release_watch_goal(1);
    let authority = ReleaseWatchAuthority::new(goal_r1.clone(), &["release.watch"]);
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    // Historical execution under revision 1 completes with a truthful receipt.
    let verified_r1 = ReleaseWatchEvidence {
        release_ref: "dcc-mcp/example@v0.1.0".into(),
        workflow_green: true,
        tag_present: true,
        github_wheel_verified: true,
        registry_listed: true,
    };
    let trig_r1 = wake_trigger("wake-hist", "idem-hist", 1, verified_r1);
    let key_r1 = semantic_evidence_key(&goal_r1, &trig_r1).expect("semantic key");
    let hist_task = match service
        .handle_revisioned_trigger(&goal_r1, "sess-race", &trig_r1, Some("Verify v0.1.0"))
        .expect("r1 delegation")
    {
        TriggerResult::Delegated { record, .. } => record.refs.task.expect("task id"),
        other => panic!("expected delegation, got {other:?}"),
    };
    let hist_notif = service
        .authority_mut()
        .verify_for_revision(&hist_task, 1, &key_r1)
        .expect("verify r1")
        .expect("r1 notification");
    assert_eq!(hist_notif.receipt, "rcpt-task-1");

    // Second surface amends the goal to revision 2 while a revision-1 follow-up is queued.
    let goal_r2 = service
        .authority_mut()
        .amend_goal_from_surface("release.watch");
    assert_eq!(goal_r2.revision, 2);

    let verified_r2 = ReleaseWatchEvidence {
        release_ref: "dcc-mcp/example@v0.2.0".into(),
        workflow_green: true,
        tag_present: true,
        github_wheel_verified: true,
        registry_listed: true,
    };
    let stale_trig = wake_trigger("wake-stale", "idem-stale", 1, verified_r2.clone());
    let stale_res = service
        .handle_revisioned_trigger(&goal_r2, "sess-race", &stale_trig, Some("Stale v0.2.0"))
        .expect("stale trigger evaluated");
    assert!(
        matches!(stale_res, TriggerResult::NoAction { outcome } if outcome.reason == "stale_goal_revision")
    );
    assert_eq!(service.authority().dispatch_count, 1);

    // Pause goal from second surface: late revision-2 trigger/result must not dispatch or notify.
    let paused_r3 = service.authority_mut().pause_goal_from_surface();
    assert!(!paused_r3.goal.active);
    assert_eq!(paused_r3.revision, 3);

    let late_trig = wake_trigger("wake-late", "idem-late", 2, verified_r2.clone());
    let late_res = service
        .handle_revisioned_trigger(&paused_r3, "sess-race", &late_trig, Some("Late v0.2.0"))
        .expect("late trigger suppressed");
    assert!(
        matches!(late_res, TriggerResult::NoAction { outcome } if outcome.reason == "goal_inactive")
    );
    let late_notif = service
        .authority_mut()
        .verify_for_revision(&hist_task, 2, "stale-late-key")
        .expect("late callback ignored");
    assert!(late_notif.is_none());
    assert_eq!(service.authority().notifications.len(), 1);
    assert_eq!(service.authority().dispatch_count, 1);

    // Historical r1 receipt remains truthful and unmodified across both surfaces.
    assert_eq!(cli.reconnect(&service, "sess-race").unwrap(), 2);
    assert_eq!(panel.reconnect(&service, "sess-race").unwrap(), 2);
    let cli_view = cli.current_projection().unwrap();
    let panel_view = panel.current_projection().unwrap();
    assert!(cli_view.shares_identities_with(panel_view));
    assert_eq!(cli_view.phase, TaskPhase::Verified);
    assert_eq!(cli_view.refs.receipt.as_deref(), Some("rcpt-task-1"));
}
