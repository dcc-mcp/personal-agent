//! Candidate local product contracts. No authority, persistence or dispatch.
//!
//! These types are not wire protocol definitions, verified receipts or
//! authenticated identities. Execution and permission remain upstream.
#![forbid(unsafe_code)]

/// Target release for a future integration adapter; not a connected service.
pub const CUEMESH_TARGET_VERSION: &str = "0.18.0";

/// Product policy describes whether to propose an action. It is not a grant.
#[cfg(feature = "policy")]
pub mod policy {
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub enum Decision {
        /// Remain quiet when no applicable product policy has been evaluated.
        #[default]
        NoAction,
        /// Request evaluation by the upstream authority, not permission to run.
        ProposeDelegation,
    }

    #[cfg(test)]
    mod tests {
        use super::Decision;

        #[test]
        fn default_is_quiet() {
            assert_eq!(Decision::default(), Decision::NoAction);
        }
    }
}

/// Client surfaces may project references to upstream-owned identities.
/// Construction does not assert that the referenced record exists or is accessible.
#[cfg(feature = "projection")]
pub mod projection {
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct UpstreamReferences {
        pub goal: String,
        pub session: String,
        pub task: Option<String>,
        pub receipt: Option<String>,
    }

    #[cfg(test)]
    mod tests {
        use super::UpstreamReferences;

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
    }
}
