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
}
