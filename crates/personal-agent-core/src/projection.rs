//! Surface-neutral projections referencing upstream-owned identities.
//!
//! Constructing a projection does not assert that the referenced upstream
//! record exists, is accessible, or authorizes any action.

/// References to upstream-owned identities shared across client surfaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamReferences {
    pub goal: String,
    pub session: String,
    pub task: Option<String>,
    pub receipt: Option<String>,
}

/// Observed lifecycle phase of a delegated item reported by the authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskPhase {
    Idle,
    Proposed,
    Delegated,
    Verified,
    Denied,
    Cancelled,
}

/// Client-side projection view derived solely from upstream snapshots/events.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurfaceProjection {
    pub surface: String,
    pub refs: UpstreamReferences,
    pub phase: TaskPhase,
    pub last_seq: u64,
}

impl SurfaceProjection {
    /// Returns true when both projections point at the exact same upstream IDs.
    pub fn shares_identities_with(&self, other: &Self) -> bool {
        self.refs == other.refs
    }
}

#[cfg(test)]
mod tests {
    use super::{SurfaceProjection, TaskPhase, UpstreamReferences};

    #[test]
    fn view_preserves_references_without_inventing_a_result() {
        let view = UpstreamReferences {
            goal: "goal-fixture".into(),
            session: "session-fixture".into(),
            task: None,
            receipt: None,
        };
        assert_eq!(view.clone(), view);
        assert!(view.receipt.is_none());
    }

    #[test]
    fn projections_compare_upstream_identities_independent_of_surface() {
        let refs = UpstreamReferences {
            goal: "goal-1".into(),
            session: "sess-1".into(),
            task: Some("task-1".into()),
            receipt: Some("rcpt-1".into()),
        };
        let cli = SurfaceProjection {
            surface: "cli".into(),
            refs: refs.clone(),
            phase: TaskPhase::Verified,
            last_seq: 2,
        };
        let panel = SurfaceProjection {
            surface: "panel".into(),
            refs,
            phase: TaskPhase::Verified,
            last_seq: 2,
        };
        assert!(cli.shares_identities_with(&panel));
    }
}
