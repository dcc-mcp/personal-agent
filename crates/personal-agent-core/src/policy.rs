//! Quiet-by-default product policy evaluation.
//!
//! A `ProposeDelegation` decision only requests upstream evaluation; it never
//! grants permission, schedules execution, or mints task/receipt identities.

/// Product policy decision for a single trigger evaluation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Decision {
    /// Remain quiet when no applicable product policy authorizes a proposal.
    #[default]
    NoAction,
    /// Request evaluation by the upstream authority, not permission to run.
    ProposeDelegation,
}

/// Product-level goal configuration owned by Personal Agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Goal {
    pub id: String,
    pub scope: String,
    pub active: bool,
    pub allow_proactive: bool,
}

/// Candidate event trigger evaluated against a goal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Trigger {
    pub id: String,
    pub goal_id: String,
    pub idempotency_key: String,
    pub requested_scope: String,
    pub actionable: bool,
}

/// Read-only evidence snapshot for a release-watch goal trigger.
///
/// Only a verified GitHub wheel artifact together with a verified registry
/// listing for a non-empty `release_ref` satisfies completion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseWatchEvidence {
    pub release_ref: String,
    pub workflow_green: bool,
    pub tag_present: bool,
    pub github_wheel_verified: bool,
    pub registry_listed: bool,
}

impl ReleaseWatchEvidence {
    /// Returns true only when both the exact wheel artifact and registry
    /// listing are verified for a non-empty release reference.
    pub fn is_complete(&self) -> bool {
        !self.release_ref.trim().is_empty() && self.github_wheel_verified && self.registry_listed
    }

    /// Deterministic semantic key shared across distinct wake IDs carrying
    /// equivalent evidence for a release reference.
    ///
    /// For completed evidence (verified wheel artifact + registry listing),
    /// irrelevant `workflow_green` / `tag_present` flag churn is excluded so
    /// duplicate wakes collapse to one stable upstream idempotency identifier.
    pub fn semantic_key(&self) -> String {
        if self.is_complete() {
            format!("{}|wheel=1|reg=1", self.release_ref.trim())
        } else {
            format!(
                "{}|wf={}|tag={}|wheel={}|reg={}",
                self.release_ref.trim(),
                u8::from(self.workflow_green),
                u8::from(self.tag_present),
                u8::from(self.github_wheel_verified),
                u8::from(self.registry_listed),
            )
        }
    }
}

/// Goal paired with its authoritative upstream revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionedGoal {
    pub goal: Goal,
    pub revision: u64,
}

/// Trigger bound to a specific goal revision and optional release evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionedTrigger {
    pub trigger: Trigger,
    pub target_revision: u64,
    pub evidence: Option<ReleaseWatchEvidence>,
}

/// Build a semantic deduplication key for an evidence-bearing trigger bound to
/// a goal revision, allowing distinct wake IDs with identical evidence to be
/// collapsed without creating a separate store.
pub fn semantic_evidence_key(goal: &RevisionedGoal, trigger: &RevisionedTrigger) -> Option<String> {
    trigger
        .evidence
        .as_ref()
        .map(|ev| format!("{}:r{}:{}", goal.goal.id, goal.revision, ev.semantic_key()))
}

/// Result of evaluating a trigger against product policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicyOutcome {
    pub decision: Decision,
    pub reason: &'static str,
    pub goal_id: String,
    pub trigger_id: String,
    pub scope: String,
}

/// Evaluate whether a trigger warrants proposing delegation upstream.
///
/// Quiet (`Decision::NoAction`) is returned unless the goal is active, matches
/// the trigger's goal and scope, allows proactive proposals, and the trigger is
/// marked actionable.
pub fn evaluate(goal: &Goal, trigger: &Trigger) -> PolicyOutcome {
    let (decision, reason) = if !goal.active {
        (Decision::NoAction, "goal_inactive")
    } else if trigger.goal_id != goal.id {
        (Decision::NoAction, "goal_mismatch")
    } else if !trigger.actionable {
        (Decision::NoAction, "trigger_not_actionable")
    } else if !goal.allow_proactive {
        (Decision::NoAction, "proactive_disabled")
    } else if trigger.requested_scope != goal.scope {
        (Decision::NoAction, "scope_mismatch")
    } else {
        (Decision::ProposeDelegation, "scoped_policy_match")
    };

    PolicyOutcome {
        decision,
        reason,
        goal_id: goal.id.clone(),
        trigger_id: trigger.id.clone(),
        scope: trigger.requested_scope.clone(),
    }
}

/// Evaluate a trigger bound to an authoritative goal revision and optional
/// read-only release-watch evidence.
///
/// Stale revisions and incomplete release evidence always return
/// `Decision::NoAction` even if the caller marked `trigger.actionable = true`.
pub fn evaluate_revisioned(goal: &RevisionedGoal, trigger: &RevisionedTrigger) -> PolicyOutcome {
    let (decision, reason) = if !goal.goal.active {
        (Decision::NoAction, "goal_inactive")
    } else if trigger.trigger.goal_id != goal.goal.id {
        (Decision::NoAction, "goal_mismatch")
    } else if trigger.target_revision != goal.revision {
        (Decision::NoAction, "stale_goal_revision")
    } else if !goal.goal.allow_proactive {
        (Decision::NoAction, "proactive_disabled")
    } else if trigger.trigger.requested_scope != goal.goal.scope {
        (Decision::NoAction, "scope_mismatch")
    } else if let Some(ev) = &trigger.evidence {
        if !ev.is_complete() {
            (Decision::NoAction, "incomplete_release_evidence")
        } else if !trigger.trigger.actionable {
            (Decision::NoAction, "trigger_not_actionable")
        } else {
            (Decision::ProposeDelegation, "scoped_policy_match")
        }
    } else if !trigger.trigger.actionable {
        (Decision::NoAction, "trigger_not_actionable")
    } else {
        (Decision::ProposeDelegation, "scoped_policy_match")
    };

    PolicyOutcome {
        decision,
        reason,
        goal_id: goal.goal.id.clone(),
        trigger_id: trigger.trigger.id.clone(),
        scope: trigger.trigger.requested_scope.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Decision, Goal, Trigger, evaluate};

    fn base_goal() -> Goal {
        Goal {
            id: "goal-1".into(),
            scope: "workspace.read".into(),
            active: true,
            allow_proactive: true,
        }
    }

    fn base_trigger() -> Trigger {
        Trigger {
            id: "trig-1".into(),
            goal_id: "goal-1".into(),
            idempotency_key: "idem-1".into(),
            requested_scope: "workspace.read".into(),
            actionable: true,
        }
    }

    #[test]
    fn default_is_quiet() {
        assert_eq!(Decision::default(), Decision::NoAction);
    }

    #[test]
    fn matching_active_goal_and_scope_proposes_delegation() {
        let out = evaluate(&base_goal(), &base_trigger());
        assert_eq!(out.decision, Decision::ProposeDelegation);
        assert_eq!(out.reason, "scoped_policy_match");
    }

    #[test]
    fn inactive_or_unmatched_triggers_stay_quiet() {
        let mut goal = base_goal();
        goal.active = false;
        assert_eq!(
            evaluate(&goal, &base_trigger()).decision,
            Decision::NoAction
        );

        let mut goal = base_goal();
        goal.allow_proactive = false;
        assert_eq!(
            evaluate(&goal, &base_trigger()).decision,
            Decision::NoAction
        );

        let mut trigger = base_trigger();
        trigger.actionable = false;
        assert_eq!(
            evaluate(&base_goal(), &trigger).decision,
            Decision::NoAction
        );

        let mut trigger = base_trigger();
        trigger.goal_id = "goal-other".into();
        assert_eq!(
            evaluate(&base_goal(), &trigger).decision,
            Decision::NoAction
        );

        let mut trigger = base_trigger();
        trigger.requested_scope = "workspace.admin".into();
        assert_eq!(
            evaluate(&base_goal(), &trigger).decision,
            Decision::NoAction
        );
    }

    #[test]
    fn incomplete_release_evidence_stays_quiet_even_when_actionable() {
        use super::{
            ReleaseWatchEvidence, RevisionedGoal, RevisionedTrigger, evaluate_revisioned,
            semantic_evidence_key,
        };

        let goal = RevisionedGoal {
            goal: base_goal(),
            revision: 1,
        };
        let incomplete_cases = [
            // workflow green alone
            ReleaseWatchEvidence {
                release_ref: "dcc-mcp/pkg@v0.1.0".into(),
                workflow_green: true,
                tag_present: false,
                github_wheel_verified: false,
                registry_listed: false,
            },
            // tag alone
            ReleaseWatchEvidence {
                release_ref: "dcc-mcp/pkg@v0.1.0".into(),
                workflow_green: false,
                tag_present: true,
                github_wheel_verified: false,
                registry_listed: false,
            },
            // wheel verified without registry listing
            ReleaseWatchEvidence {
                release_ref: "dcc-mcp/pkg@v0.1.0".into(),
                workflow_green: true,
                tag_present: true,
                github_wheel_verified: true,
                registry_listed: false,
            },
            // registry listed without wheel verification
            ReleaseWatchEvidence {
                release_ref: "dcc-mcp/pkg@v0.1.0".into(),
                workflow_green: true,
                tag_present: true,
                github_wheel_verified: false,
                registry_listed: true,
            },
        ];

        for evidence in incomplete_cases {
            let trig = RevisionedTrigger {
                trigger: base_trigger(),
                target_revision: 1,
                evidence: Some(evidence),
            };
            let out = evaluate_revisioned(&goal, &trig);
            assert_eq!(out.decision, Decision::NoAction);
            assert_eq!(out.reason, "incomplete_release_evidence");
        }

        // Distinct wake IDs with identical incomplete evidence produce the same semantic key.
        let ev = ReleaseWatchEvidence {
            release_ref: "dcc-mcp/pkg@v0.1.0".into(),
            workflow_green: true,
            tag_present: false,
            github_wheel_verified: false,
            registry_listed: false,
        };
        let mut wake_a = base_trigger();
        wake_a.id = "wake-a".into();
        wake_a.idempotency_key = "idem-a".into();
        let mut wake_b = base_trigger();
        wake_b.id = "wake-b".into();
        wake_b.idempotency_key = "idem-b".into();
        let key_a = semantic_evidence_key(
            &goal,
            &RevisionedTrigger {
                trigger: wake_a,
                target_revision: 1,
                evidence: Some(ev.clone()),
            },
        );
        let key_b = semantic_evidence_key(
            &goal,
            &RevisionedTrigger {
                trigger: wake_b,
                target_revision: 1,
                evidence: Some(ev),
            },
        );
        assert_eq!(key_a, key_b);
    }

    #[test]
    fn stale_revision_and_paused_goal_stay_quiet_while_verified_release_proposes() {
        use super::{ReleaseWatchEvidence, RevisionedGoal, RevisionedTrigger, evaluate_revisioned};

        let verified = ReleaseWatchEvidence {
            release_ref: "dcc-mcp/pkg@v0.1.0".into(),
            workflow_green: true,
            tag_present: true,
            github_wheel_verified: true,
            registry_listed: true,
        };

        let active_r2 = RevisionedGoal {
            goal: base_goal(),
            revision: 2,
        };
        let stale = RevisionedTrigger {
            trigger: base_trigger(),
            target_revision: 1,
            evidence: Some(verified.clone()),
        };
        let stale_out = evaluate_revisioned(&active_r2, &stale);
        assert_eq!(stale_out.decision, Decision::NoAction);
        assert_eq!(stale_out.reason, "stale_goal_revision");

        let mut paused = active_r2.clone();
        paused.goal.active = false;
        let current = RevisionedTrigger {
            trigger: base_trigger(),
            target_revision: 2,
            evidence: Some(verified),
        };
        let paused_out = evaluate_revisioned(&paused, &current);
        assert_eq!(paused_out.decision, Decision::NoAction);
        assert_eq!(paused_out.reason, "goal_inactive");

        let ok_out = evaluate_revisioned(&active_r2, &current);
        assert_eq!(ok_out.decision, Decision::ProposeDelegation);
        assert_eq!(ok_out.reason, "scoped_policy_match");

        // Completed evidence key ignores workflow_green / tag_present churn.
        let mut flipped_flags = ReleaseWatchEvidence {
            release_ref: "dcc-mcp/pkg@v0.1.0".into(),
            workflow_green: false,
            tag_present: false,
            github_wheel_verified: true,
            registry_listed: true,
        };
        let baseline_key = super::semantic_evidence_key(&active_r2, &current);
        let flipped_key = super::semantic_evidence_key(
            &active_r2,
            &RevisionedTrigger {
                trigger: base_trigger(),
                target_revision: 2,
                evidence: Some(flipped_flags.clone()),
            },
        );
        assert_eq!(baseline_key, flipped_key);
        flipped_flags.release_ref = "dcc-mcp/pkg@v0.2.0".into();
        assert_ne!(
            baseline_key,
            super::semantic_evidence_key(
                &active_r2,
                &RevisionedTrigger {
                    trigger: base_trigger(),
                    target_revision: 2,
                    evidence: Some(flipped_flags),
                },
            )
        );
    }
}
