//! Minimal service facade delegating execution and authorization upstream.
//!
//! This module does not implement a scheduler, durable ledger, or permission
//! store. Callers supply an [`UpstreamAuthority`] representing the CueMesh
//! contract boundary.

use std::fmt;

use crate::policy::{
    self, Decision, Goal, PolicyOutcome, RevisionedGoal, RevisionedTrigger, Trigger,
};
use crate::projection::{TaskPhase, UpstreamReferences};

/// Errors surfaced across the service / authority boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceError {
    EmptyField(&'static str),
    Unauthorized {
        reason: String,
    },
    PermissionDenied {
        scope: String,
        reason: String,
    },
    Conflict {
        reason: String,
    },
    RevisionConflict {
        expected: u64,
        current: u64,
        reason: String,
    },
    UnsupportedCapability {
        capability: &'static str,
        reason: String,
        /// Populated when upstream returned HTTP 2xx before capability
        /// validation failed, meaning the mutation may already have been
        /// applied (for example, a started `run_id` or saved `schedule_id`).
        /// Callers must inspect upstream state rather than blindly retrying.
        applied_id: Option<String>,
    },
    TaskNotFound {
        task_id: String,
    },
    SessionNotFound {
        session_id: String,
    },
    InvalidTransition {
        from: TaskPhase,
        to: TaskPhase,
    },
    Transport {
        reason: String,
    },
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField(field) => write!(f, "field `{field}` must not be empty"),
            Self::Unauthorized { reason } => write!(f, "unauthorized: {reason}"),
            Self::PermissionDenied { scope, reason } => {
                write!(f, "permission denied for scope `{scope}`: {reason}")
            }
            Self::Conflict { reason } => write!(f, "conflict: {reason}"),
            Self::RevisionConflict {
                expected,
                current,
                reason,
            } => write!(
                f,
                "revision conflict (expected {expected}, current {current}): {reason}"
            ),
            Self::UnsupportedCapability {
                capability,
                reason,
                applied_id,
            } => match applied_id {
                Some(id) => write!(
                    f,
                    "unsupported capability `{capability}` (may have applied `{id}`): {reason}"
                ),
                None => write!(f, "unsupported capability `{capability}`: {reason}"),
            },
            Self::TaskNotFound { task_id } => write!(f, "task `{task_id}` not found"),
            Self::SessionNotFound { session_id } => write!(f, "session `{session_id}` not found"),
            Self::InvalidTransition { from, to } => {
                write!(f, "invalid task transition from {from:?} to {to:?}")
            }
            Self::Transport { reason } => write!(f, "transport error: {reason}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// `user_task.intent` values for unified task journal coordination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskIntent {
    New,
    Resume,
    Reopen,
    Correct,
}

/// Optional `user_task` hint forwarded with a delegation request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskIntentHint {
    pub intent: TaskIntent,
    pub alias: Option<String>,
    pub target_id: Option<String>,
    pub summary: Option<String>,
}

/// Request forwarded to the upstream authority after a policy proposal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DelegationRequest {
    pub goal_id: String,
    pub session_id: String,
    pub trigger_id: String,
    pub idempotency_key: String,
    pub scope: String,
    pub content: Option<String>,
    pub context: Option<String>,
    pub user_task: Option<TaskIntentHint>,
    pub parent_run_id: Option<String>,
    pub target_agent_id: Option<String>,
}

/// Authoritative record returned by the upstream execution boundary.
///
/// Distinct identifiers are preserved separately so callers never conflate
/// `goal` (`refs.goal`), `session` (`refs.session`), `user_task_id`,
/// execution `run_id` (`refs.task`), `parent_run_id`, `child_run_id`, and
/// receipt (`refs.receipt`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DelegationRecord {
    pub refs: UpstreamReferences,
    pub user_task_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub child_run_id: Option<String>,
    pub phase: TaskPhase,
    pub idempotency_key: String,
    pub scope: String,
    pub seq: u64,
}

/// Snapshot of upstream-owned records for a single session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub records: Vec<DelegationRecord>,
    pub latest_seq: u64,
}

/// Outcome of handling a trigger through product policy and upstream delegation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TriggerResult {
    NoAction {
        outcome: PolicyOutcome,
    },
    Delegated {
        outcome: PolicyOutcome,
        record: Box<DelegationRecord>,
    },
}

/// Boundary trait representing CueMesh's sole scheduling, execution,
/// persistence, and permission authority.
pub trait UpstreamAuthority {
    fn submit_delegation(
        &mut self,
        request: &DelegationRequest,
    ) -> Result<DelegationRecord, ServiceError>;

    fn verify_result(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError>;

    fn cancel_task(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError>;

    fn snapshot_session(&self, session_id: &str) -> Result<SessionSnapshot, ServiceError>;

    fn events_since(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<DelegationRecord>, ServiceError>;

    /// Replay events strictly after `after_seq`, or from the authority's
    /// initial cursor when `after_seq` is `None` (so sequence `0` is included).
    fn events_since_cursor(
        &self,
        session_id: &str,
        after_seq: Option<u64>,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        self.events_since(session_id, after_seq.unwrap_or(0))
    }
}

/// Thin product service coordinating policy checks with an upstream authority.
#[derive(Debug)]
pub struct PersonalAgentService<A: UpstreamAuthority> {
    authority: A,
}

impl<A: UpstreamAuthority> PersonalAgentService<A> {
    pub fn new(authority: A) -> Self {
        Self { authority }
    }

    pub fn authority(&self) -> &A {
        &self.authority
    }

    pub fn authority_mut(&mut self) -> &mut A {
        &mut self.authority
    }

    /// Evaluate a trigger bound to an authoritative goal revision and optional
    /// read-only release-watch evidence.
    ///
    /// Stale revisions and incomplete release evidence return
    /// `TriggerResult::NoAction` without forwarding upstream, even if the
    /// caller marked `trigger.actionable = true`.
    ///
    /// When evidence is present and complete, the stable scoped semantic
    /// evidence key (goal ID, goal revision, and pinned artifact/registry
    /// identity) is forwarded as `DelegationRequest.idempotency_key` so real
    /// upstream HTTP authorities collapse equivalent wakes. Non-evidence
    /// triggers preserve the caller's original `idempotency_key`.
    pub fn handle_revisioned_trigger(
        &mut self,
        goal: &RevisionedGoal,
        session_id: &str,
        trigger: &RevisionedTrigger,
        content: Option<&str>,
    ) -> Result<TriggerResult, ServiceError> {
        require_non_empty("goal.id", &goal.goal.id)?;
        require_non_empty("session_id", session_id)?;
        require_non_empty("trigger.id", &trigger.trigger.id)?;
        require_non_empty("trigger.idempotency_key", &trigger.trigger.idempotency_key)?;
        require_non_empty("trigger.requested_scope", &trigger.trigger.requested_scope)?;

        let outcome = policy::evaluate_revisioned(goal, trigger);
        if outcome.decision == Decision::NoAction {
            return Ok(TriggerResult::NoAction { outcome });
        }

        let semantic_key = policy::semantic_evidence_key(goal, trigger);
        let idempotency_key = semantic_key
            .clone()
            .unwrap_or_else(|| trigger.trigger.idempotency_key.clone());
        let request = DelegationRequest {
            goal_id: goal.goal.id.clone(),
            session_id: session_id.to_string(),
            trigger_id: trigger.trigger.id.clone(),
            idempotency_key,
            scope: trigger.trigger.requested_scope.clone(),
            content: content.map(str::to_string),
            context: semantic_key,
            user_task: None,
            parent_run_id: None,
            target_agent_id: None,
        };
        let record = self.authority.submit_delegation(&request)?;
        Ok(TriggerResult::Delegated {
            outcome,
            record: Box::new(record),
        })
    }

    /// Evaluate a trigger once at the service boundary; only forward upstream
    /// when product policy returns `Decision::ProposeDelegation`.
    pub fn handle_trigger(
        &mut self,
        goal: &Goal,
        session_id: &str,
        trigger: &Trigger,
    ) -> Result<TriggerResult, ServiceError> {
        self.handle_trigger_inner(goal, session_id, trigger, None, None, None, None, None)
    }

    /// Evaluate a trigger carrying caller-supplied goal content, bounded
    /// context, optional `user_task` intent, parent run lineage, and target
    /// agent selection.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_goal_trigger(
        &mut self,
        goal: &Goal,
        session_id: &str,
        trigger: &Trigger,
        content: &str,
        context: Option<&str>,
        user_task: Option<TaskIntentHint>,
        parent_run_id: Option<&str>,
        target_agent_id: Option<&str>,
    ) -> Result<TriggerResult, ServiceError> {
        require_non_empty("content", content)?;
        self.handle_trigger_inner(
            goal,
            session_id,
            trigger,
            Some(content),
            context,
            user_task,
            parent_run_id,
            target_agent_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_trigger_inner(
        &mut self,
        goal: &Goal,
        session_id: &str,
        trigger: &Trigger,
        content: Option<&str>,
        context: Option<&str>,
        user_task: Option<TaskIntentHint>,
        parent_run_id: Option<&str>,
        target_agent_id: Option<&str>,
    ) -> Result<TriggerResult, ServiceError> {
        require_non_empty("goal.id", &goal.id)?;
        require_non_empty("session_id", session_id)?;
        require_non_empty("trigger.id", &trigger.id)?;
        require_non_empty("trigger.idempotency_key", &trigger.idempotency_key)?;
        require_non_empty("trigger.requested_scope", &trigger.requested_scope)?;

        let outcome = policy::evaluate(goal, trigger);
        if outcome.decision == Decision::NoAction {
            return Ok(TriggerResult::NoAction { outcome });
        }

        let request = DelegationRequest {
            goal_id: goal.id.clone(),
            session_id: session_id.to_string(),
            trigger_id: trigger.id.clone(),
            idempotency_key: trigger.idempotency_key.clone(),
            scope: trigger.requested_scope.clone(),
            content: content.map(str::to_string),
            context: context.map(str::to_string),
            user_task,
            parent_run_id: parent_run_id.map(str::to_string),
            target_agent_id: target_agent_id.map(str::to_string),
        };
        let record = self.authority.submit_delegation(&request)?;
        Ok(TriggerResult::Delegated {
            outcome,
            record: Box::new(record),
        })
    }

    pub fn verify(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        require_non_empty("task_id", task_id)?;
        self.authority.verify_result(task_id)
    }

    pub fn cancel(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        require_non_empty("task_id", task_id)?;
        self.authority.cancel_task(task_id)
    }

    pub fn sync_session(&self, session_id: &str) -> Result<SessionSnapshot, ServiceError> {
        require_non_empty("session_id", session_id)?;
        self.authority.snapshot_session(session_id)
    }

    pub fn replay_since(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        require_non_empty("session_id", session_id)?;
        self.authority.events_since(session_id, after_seq)
    }

    pub fn replay_since_cursor(
        &self,
        session_id: &str,
        after_seq: Option<u64>,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        require_non_empty("session_id", session_id)?;
        self.authority.events_since_cursor(session_id, after_seq)
    }
}

fn require_non_empty(field: &'static str, value: &str) -> Result<(), ServiceError> {
    if value.trim().is_empty() {
        Err(ServiceError::EmptyField(field))
    } else {
        Ok(())
    }
}
