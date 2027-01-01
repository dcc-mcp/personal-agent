//! Surface-neutral, provenance-aware personal memory policy.
//!
//! This module never stores facts, predicates, or task status. CueMesh remains
//! the sole memory and authorization authority; these types only validate
//! caller-supplied candidates, explain why a fact may be used, and produce
//! upstream memory-update requests for explicit user corrections, retirement,
//! or forgetting.

use std::fmt;

/// Scope in which a candidate memory may be considered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryScope {
    pub account_id: String,
    pub project_id: String,
    pub agent_id: String,
}

impl MemoryScope {
    pub fn new(
        account_id: impl Into<String>,
        project_id: impl Into<String>,
        agent_id: impl Into<String>,
    ) -> Self {
        Self {
            account_id: account_id.into(),
            project_id: project_id.into(),
            agent_id: agent_id.into(),
        }
    }

    /// Returns true only when all three identifying fields are non-blank.
    pub fn is_valid(&self) -> bool {
        !self.account_id.trim().is_empty()
            && !self.project_id.trim().is_empty()
            && !self.agent_id.trim().is_empty()
    }

    /// Keys account, project, and agent identity without concatenating them
    /// into an ambiguous string.
    pub fn key(&self) -> impl Eq + fmt::Debug + use<> {
        (
            self.account_id.trim().to_owned(),
            self.project_id.trim().to_owned(),
            self.agent_id.trim().to_owned(),
        )
    }
}

/// Lifecycle class of a candidate memory record.
///
/// Only `UserApproved` durable facts/preferences and `CurrentGoal` state are
/// eligible for recall or proactive follow-up. `Observation` and
/// `ConversationEvidence` are never promoted on observation alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryClass {
    UserApproved,
    CurrentGoal,
    Observation,
    ConversationEvidence,
}

impl MemoryClass {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::UserApproved => "user_approved",
            Self::CurrentGoal => "current_goal",
            Self::Observation => "observation",
            Self::ConversationEvidence => "conversation_evidence",
        }
    }

    /// Returns true for classes that may be recalled by an authorized surface.
    pub fn is_recallable(self) -> bool {
        matches!(self, Self::UserApproved | Self::CurrentGoal)
    }
}

/// Upstream-enforced sharing policy carried on a candidate memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemorySharing {
    LocalOnly,
    PersonalCloud,
    TeamShared,
}

impl MemorySharing {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::LocalOnly => "local_only",
            Self::PersonalCloud => "personal_cloud",
            Self::TeamShared => "team_shared",
        }
    }
}

/// Provenance of a candidate memory entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryProvenance {
    pub source_ref: String,
    pub captured_at: String,
    pub scope: MemoryScope,
    pub sharing: MemorySharing,
}

impl MemoryProvenance {
    pub fn is_valid(&self) -> bool {
        !self.source_ref.trim().is_empty()
            && !self.captured_at.trim().is_empty()
            && self.scope.is_valid()
    }
}

/// A caller-supplied candidate fact, preference, or goal state.
///
/// `retired` and `superseded_by` are authority-reported states; callers never
/// manufacture them for a live fact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryCandidate {
    pub id: String,
    pub content: String,
    pub class: MemoryClass,
    pub provenance: MemoryProvenance,
    pub task_id: Option<String>,
    pub task_revision: Option<u64>,
    pub superseded_by: Option<String>,
    pub retired: bool,
}

impl MemoryCandidate {
    /// Returns true when the candidate has a well-formed identity, non-empty
    /// content, valid provenance, and no blank task identity when one is bound.
    pub fn is_well_formed(&self) -> bool {
        !self.id.trim().is_empty()
            && !self.content.trim().is_empty()
            && self.provenance.is_valid()
            && self.task_id.as_ref().is_none_or(|id| !id.trim().is_empty())
    }

    fn belongs_to(&self, scope: &MemoryScope) -> bool {
        !self.retired && self.superseded_by.is_none() && self.provenance.scope.key() == scope.key()
    }
}

/// Why a candidate is ineligible for recall.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecallRejection {
    MalformedCandidate,
    ScopeMismatch,
    Retired,
    Superseded,
    ObservationNotPromoted,
    ConversationEvidenceNotPromoted,
    RawSecretContent,
    MissingCurrentTaskRevision,
    StaleTaskRevision { expected: u64, current: u64 },
}

impl fmt::Display for RecallRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedCandidate => write!(f, "malformed candidate"),
            Self::ScopeMismatch => write!(f, "scope mismatch"),
            Self::Retired => write!(f, "retired memory"),
            Self::Superseded => write!(f, "superseded memory"),
            Self::ObservationNotPromoted => write!(f, "observation was never user-approved"),
            Self::ConversationEvidenceNotPromoted => {
                write!(f, "transient conversation evidence is not a durable fact")
            }
            Self::RawSecretContent => write!(f, "candidate contains raw secret material"),
            Self::MissingCurrentTaskRevision => {
                write!(
                    f,
                    "authoritative task revision is required for a task-bound goal"
                )
            }
            Self::StaleTaskRevision { expected, current } => {
                write!(
                    f,
                    "stale task revision (expected {expected}, current {current})"
                )
            }
        }
    }
}

/// Failure to build a valid upstream memory update request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CorrectionError {
    EmptyField(&'static str),
    InvalidScope,
    UnexpectedContent,
    RawSecretContent,
}

impl fmt::Display for CorrectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField(field) => write!(f, "field `{field}` must not be empty"),
            Self::InvalidScope => write!(f, "memory scope is incomplete"),
            Self::UnexpectedContent => write!(f, "retire and forget must not carry content"),
            Self::RawSecretContent => write!(f, "memory content contains raw secret material"),
        }
    }
}

impl std::error::Error for CorrectionError {}

/// User-visible explanation for a recalled candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecallExplanation {
    pub memory_id: String,
    pub class: MemoryClass,
    pub source_ref: String,
    pub captured_at: String,
    pub sharing: MemorySharing,
    pub scope: MemoryScope,
}

/// Read-only recall decision for a single candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecallDecision {
    Recall { explanation: RecallExplanation },
    Reject { reason: RecallRejection },
}

/// Evaluate one candidate for user-visible recall in `scope`.
///
/// Recalls only well-formed, active, user-approved or current-goal candidates
/// from the exact account/project/agent scope. A task-bound current goal must
/// carry a `task_revision` matching `current_task_revision`; candidates with a
/// revision likewise require a matching current revision. Unbound preferences
/// remain eligible without a task revision. Never promotes observations or
/// private message evidence, and never recalls raw secret material.
pub fn evaluate_recall(
    candidate: &MemoryCandidate,
    scope: &MemoryScope,
    current_task_revision: Option<u64>,
) -> RecallDecision {
    let reject = |reason| RecallDecision::Reject { reason };

    if !scope.is_valid() {
        return reject(RecallRejection::MalformedCandidate);
    }
    if !candidate.is_well_formed() {
        return reject(RecallRejection::MalformedCandidate);
    }
    if candidate.retired {
        return reject(RecallRejection::Retired);
    }
    if candidate.superseded_by.is_some() {
        return reject(RecallRejection::Superseded);
    }
    if !candidate.belongs_to(scope) {
        return reject(RecallRejection::ScopeMismatch);
    }
    if contains_raw_secret(&candidate.content) {
        return reject(RecallRejection::RawSecretContent);
    }
    match candidate.class {
        MemoryClass::UserApproved | MemoryClass::CurrentGoal => {}
        MemoryClass::Observation => return reject(RecallRejection::ObservationNotPromoted),
        MemoryClass::ConversationEvidence => {
            return reject(RecallRejection::ConversationEvidenceNotPromoted);
        }
    }
    if candidate.class == MemoryClass::CurrentGoal
        && candidate.task_id.is_some()
        && candidate.task_revision.is_none()
    {
        return reject(RecallRejection::MissingCurrentTaskRevision);
    }
    match (candidate.task_revision, current_task_revision) {
        (Some(_), None) => return reject(RecallRejection::MissingCurrentTaskRevision),
        (Some(expected), Some(current)) if expected != current => {
            return reject(RecallRejection::StaleTaskRevision { expected, current });
        }
        _ => {}
    }

    RecallDecision::Recall {
        explanation: RecallExplanation {
            memory_id: candidate.id.clone(),
            class: candidate.class,
            source_ref: candidate.provenance.source_ref.clone(),
            captured_at: candidate.provenance.captured_at.clone(),
            sharing: candidate.provenance.sharing,
            scope: candidate.provenance.scope.clone(),
        },
    }
}

/// Explicit user action on an existing memory, forwarded to the upstream
/// memory update endpoint without changing sharing policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CorrectionAction {
    Correct,
    Retire,
    Forget,
}

impl CorrectionAction {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Correct => "correct",
            Self::Retire => "retire",
            Self::Forget => "forget",
        }
    }
}

/// Caller-supplied correction input bound to one upstream memory identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CorrectionRequest {
    pub action: CorrectionAction,
    pub target_id: String,
    pub content: String,
    pub source_event_id: String,
    pub captured_at: String,
    pub scope: MemoryScope,
    pub sharing: MemorySharing,
    pub source_ref: String,
}

/// Upstream update request payload emitted after boundary validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryUpdatePayload {
    pub action: String,
    pub content: String,
    pub source_event_id: String,
    pub captured_at: String,
    pub supersedes: String,
    pub memory_class: String,
    pub sharing: String,
    pub account_id: String,
    pub project_id: String,
    pub agent_id: String,
    pub source_ref: String,
}

/// Validate a user correction, retirement, or forget request and construct the
/// exact payload to forward upstream.
///
/// `Correct` requires a non-empty replacement `content`, while `Retire` and
/// `Forget` require empty `content` so a destructive request cannot carry a
/// new persisted fact. Sharing is preserved verbatim and never broadened here.
pub fn build_correction(
    request: &CorrectionRequest,
) -> Result<MemoryUpdatePayload, CorrectionError> {
    if request.target_id.trim().is_empty() {
        return Err(CorrectionError::EmptyField("target_id"));
    }
    if request.source_event_id.trim().is_empty() {
        return Err(CorrectionError::EmptyField("source_event_id"));
    }
    if request.source_ref.trim().is_empty() {
        return Err(CorrectionError::EmptyField("source_ref"));
    }
    if request.captured_at.trim().is_empty() {
        return Err(CorrectionError::EmptyField("captured_at"));
    }
    if !request.scope.is_valid() {
        return Err(CorrectionError::InvalidScope);
    }
    let content = request.content.trim();
    if content.is_empty() && request.action == CorrectionAction::Correct {
        return Err(CorrectionError::EmptyField("content"));
    }
    if !content.is_empty() && request.action != CorrectionAction::Correct {
        return Err(CorrectionError::UnexpectedContent);
    }
    if contains_raw_secret(content) {
        return Err(CorrectionError::RawSecretContent);
    }

    Ok(MemoryUpdatePayload {
        action: request.action.as_wire().into(),
        content: content.to_owned(),
        source_event_id: request.source_event_id.trim().to_owned(),
        captured_at: request.captured_at.trim().to_owned(),
        supersedes: request.target_id.trim().to_owned(),
        memory_class: MemoryClass::UserApproved.as_wire().into(),
        sharing: request.sharing.as_wire().into(),
        account_id: request.scope.account_id.trim().to_owned(),
        project_id: request.scope.project_id.trim().to_owned(),
        agent_id: request.scope.agent_id.trim().to_owned(),
        source_ref: request.source_ref.trim().to_owned(),
    })
}

/// Reject obvious credential-looking strings so raw secrets are never persisted
/// as personal memory content. This is a boundary guard, not a secret scanner.
fn contains_raw_secret(content: &str) -> bool {
    let lowered = content.to_ascii_lowercase();
    let mut after_bearer = false;
    for token in lowered.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        // Repeated separators yield empty or punctuation-only tokens that must
        // not clear the bearer marker before the credential arrives.
        if !token.bytes().any(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if is_credential_token(token) || (after_bearer && is_plausible_secret_body(token)) {
            return true;
        }
        after_bearer = token == "bearer";
    }
    lowered.contains("api_key=")
        || lowered.contains("api key:")
        || lowered.contains("password=")
        || lowered.contains("password:")
}

/// Detect credential-shaped tokens on token boundaries with a plausible body,
/// so ordinary prose such as "task-specific" or "format_markdown" is allowed.
fn is_credential_token(token: &str) -> bool {
    token
        .strip_prefix("mat_")
        .or_else(|| token.strip_prefix("mul_"))
        .or_else(|| token.strip_prefix("ghp_"))
        .or_else(|| token.strip_prefix("sk-"))
        .is_some_and(is_plausible_secret_body)
}

fn is_plausible_secret_body(body: &str) -> bool {
    body.len() >= 12 && body.bytes().any(|b| b.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> MemoryScope {
        MemoryScope::new("acct-a", "project-a", "agent-a")
    }

    fn candidate() -> MemoryCandidate {
        MemoryCandidate {
            id: "mem-1".into(),
            content: "Prefer concise bullet summaries".into(),
            class: MemoryClass::UserApproved,
            provenance: MemoryProvenance {
                source_ref: "evt-1".into(),
                captured_at: "2027-01-01T00:00:00Z".into(),
                scope: scope(),
                sharing: MemorySharing::PersonalCloud,
            },
            task_id: None,
            task_revision: None,
            superseded_by: None,
            retired: false,
        }
    }

    #[test]
    fn recall_returns_explanation_with_provenance() {
        let decision = evaluate_recall(&candidate(), &scope(), None);
        match decision {
            RecallDecision::Recall { explanation } => {
                assert_eq!(explanation.memory_id, "mem-1");
                assert_eq!(explanation.source_ref, "evt-1");
                assert_eq!(explanation.captured_at, "2027-01-01T00:00:00Z");
                assert_eq!(explanation.sharing, MemorySharing::PersonalCloud);
                assert_eq!(explanation.scope, scope());
            }
            other => panic!("expected recall, got {other:?}"),
        }
    }

    #[test]
    fn recall_rejects_in_scope_observations_retired_and_stale_revisions() {
        let mut obs = candidate();
        obs.class = MemoryClass::Observation;
        assert_eq!(
            evaluate_recall(&obs, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::ObservationNotPromoted
            }
        );

        let mut ev = candidate();
        ev.class = MemoryClass::ConversationEvidence;
        assert_eq!(
            evaluate_recall(&ev, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::ConversationEvidenceNotPromoted
            }
        );

        let mut retired = candidate();
        retired.retired = true;
        assert_eq!(
            evaluate_recall(&retired, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::Retired
            }
        );

        let mut superseded = candidate();
        superseded.superseded_by = Some("mem-2".into());
        assert_eq!(
            evaluate_recall(&superseded, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::Superseded
            }
        );

        let mut goal = candidate();
        goal.class = MemoryClass::CurrentGoal;
        goal.task_revision = Some(2);
        assert_eq!(
            evaluate_recall(&goal, &scope(), Some(3)),
            RecallDecision::Reject {
                reason: RecallRejection::StaleTaskRevision {
                    expected: 2,
                    current: 3
                }
            }
        );
        assert!(matches!(
            evaluate_recall(&goal, &scope(), Some(2)),
            RecallDecision::Recall { .. }
        ));
        assert_eq!(
            evaluate_recall(&goal, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::MissingCurrentTaskRevision
            }
        );

        let mut task_bound = goal;
        task_bound.task_id = Some("task-3".into());
        assert!(task_bound.is_well_formed());
        assert!(matches!(
            evaluate_recall(&task_bound, &scope(), Some(2)),
            RecallDecision::Recall { .. }
        ));
        // A task-bound goal without its own revision cannot prove it is current.
        let mut missing_revision = task_bound.clone();
        missing_revision.task_revision = None;
        assert_eq!(
            evaluate_recall(&missing_revision, &scope(), Some(2)),
            RecallDecision::Reject {
                reason: RecallRejection::MissingCurrentTaskRevision
            }
        );
        assert_eq!(
            evaluate_recall(&missing_revision, &scope(), None),
            RecallDecision::Reject {
                reason: RecallRejection::MissingCurrentTaskRevision
            }
        );
        let mut blank_task = task_bound;
        blank_task.task_id = Some("  ".into());
        assert!(!blank_task.is_well_formed());
        assert_eq!(
            evaluate_recall(&blank_task, &scope(), Some(2)),
            RecallDecision::Reject {
                reason: RecallRejection::MalformedCandidate
            }
        );
    }

    #[test]
    fn recall_rejects_cross_scope_and_raw_secrets() {
        assert_eq!(
            evaluate_recall(
                &candidate(),
                &MemoryScope::new("acct-b", "project-a", "agent-a"),
                None
            ),
            RecallDecision::Reject {
                reason: RecallRejection::ScopeMismatch
            }
        );
        assert_eq!(
            evaluate_recall(
                &candidate(),
                &MemoryScope::new("acct-a", "project-b", "agent-a"),
                None
            ),
            RecallDecision::Reject {
                reason: RecallRejection::ScopeMismatch
            }
        );
        assert_eq!(
            evaluate_recall(
                &candidate(),
                &MemoryScope::new("acct-a", "project-a", "agent-b"),
                None
            ),
            RecallDecision::Reject {
                reason: RecallRejection::ScopeMismatch
            }
        );

        for secret_text in [
            "Use token mat_abc1234567890",
            "Use token mul_abc1234567890",
            "Use token ghp_abc1234567890",
            "Use token sk-abc1234567890",
            "Authorization: Bearer abc1234567890",
            "Authorization: Bearer  abc1234567890",
            "Authorization: Bearer -- abc1234567890",
            "Set api_key=abc1234567890 or password: abc1234567890",
        ] {
            let mut secret = candidate();
            secret.content = secret_text.into();
            assert_eq!(
                evaluate_recall(&secret, &scope(), None),
                RecallDecision::Reject {
                    reason: RecallRejection::RawSecretContent
                },
                "expected secret rejection for {secret_text}"
            );
        }

        for ordinary_text in [
            "Prefer task-specific summaries",
            "Use format_markdown for summaries",
            "Keep sk-s short labels for review",
        ] {
            let mut ordinary = candidate();
            ordinary.content = ordinary_text.into();
            assert!(
                matches!(
                    evaluate_recall(&ordinary, &scope(), None),
                    RecallDecision::Recall { .. }
                ),
                "expected ordinary text to be recallable: {ordinary_text}"
            );
        }
    }

    fn correction(action: CorrectionAction, content: &str) -> CorrectionRequest {
        CorrectionRequest {
            action,
            target_id: "mem-1".into(),
            content: content.into(),
            source_event_id: "evt-2".into(),
            captured_at: "2027-01-01T00:00:02Z".into(),
            scope: scope(),
            sharing: MemorySharing::LocalOnly,
            source_ref: "evt-2".into(),
        }
    }

    #[test]
    fn correction_preserves_sharing_and_trims_boundary_fields() {
        let mut req = correction(CorrectionAction::Correct, "  Prefer paragraphs  ");
        req.target_id = "  mem-1  ".into();
        req.source_event_id = "  evt-2  ".into();
        req.captured_at = "  2027-01-01T00:00:02Z  ".into();
        req.source_ref = "  evt-2  ".into();
        req.scope = MemoryScope::new("  acct-a  ", " project-a ", "agent-a ");

        let payload = build_correction(&req).expect("correction");
        assert_eq!(payload.action, "correct");
        assert_eq!(payload.content, "Prefer paragraphs");
        assert_eq!(payload.supersedes, "mem-1");
        assert_eq!(payload.source_event_id, "evt-2");
        assert_eq!(payload.captured_at, "2027-01-01T00:00:02Z");
        assert_eq!(payload.source_ref, "evt-2");
        assert_eq!(payload.sharing, "local_only");
        assert_eq!(payload.account_id, "acct-a");
        assert_eq!(payload.project_id, "project-a");
        assert_eq!(payload.agent_id, "agent-a");
    }

    #[test]
    fn retire_and_forget_cannot_carry_new_content() {
        for action in [CorrectionAction::Retire, CorrectionAction::Forget] {
            assert_eq!(
                build_correction(&correction(action, "Prefer paragraphs")),
                Err(CorrectionError::UnexpectedContent)
            );
            let payload = build_correction(&correction(action, "")).expect("retirement");
            assert_eq!(payload.action, action.as_wire());
            assert!(payload.content.is_empty());
            assert_eq!(payload.supersedes, "mem-1");
        }
    }

    #[test]
    fn malformed_and_secret_corrections_fail_closed() {
        let mut req = correction(CorrectionAction::Correct, "Prefer paragraphs");
        req.scope = MemoryScope::new("", "project-a", "agent-a");
        assert_eq!(build_correction(&req), Err(CorrectionError::InvalidScope));

        for secret_text in [
            "Use ghp_secretvalue123456",
            "Authorization: Bearer abc1234567890",
            "Authorization: Bearer  abc1234567890",
        ] {
            let req = correction(CorrectionAction::Correct, secret_text);
            assert_eq!(
                build_correction(&req),
                Err(CorrectionError::RawSecretContent),
                "expected secret rejection for correction: {secret_text}"
            );
        }

        let req = correction(CorrectionAction::Correct, "Prefer task-specific summaries");
        assert!(build_correction(&req).is_ok());

        let req = correction(CorrectionAction::Correct, "   ");
        assert_eq!(
            build_correction(&req),
            Err(CorrectionError::EmptyField("content"))
        );

        let mut req = correction(CorrectionAction::Correct, "Prefer paragraphs");
        req.target_id.clear();
        assert_eq!(
            build_correction(&req),
            Err(CorrectionError::EmptyField("target_id"))
        );

        let mut req = correction(CorrectionAction::Correct, "Prefer paragraphs");
        req.captured_at.clear();
        assert_eq!(
            build_correction(&req),
            Err(CorrectionError::EmptyField("captured_at"))
        );
    }
}
