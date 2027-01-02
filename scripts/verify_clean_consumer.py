#!/usr/bin/env python3
"""Link and call a staged candidate SDK from a clean external Rust workspace."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

TAG_RE = re.compile(r"^v(\d+\.\d+\.\d+)-candidate\.(\d+)$")

MAIN_RS = r'''
use personal_agent_core::http_adapter::{CueMeshHttpAuthority, HttpAdapterConfig, NotificationMode};
use personal_agent_core::policy::{Decision, Goal, RevisionedGoal, RevisionedTrigger, Trigger, evaluate, evaluate_revisioned};
use personal_agent_core::projection::{TaskPhase, UpstreamReferences};
use personal_agent_core::service::{PersonalAgentService, UpstreamAuthority};
use personal_agent_core::{CUEMESH_READINESS_TARGET_VERSION, CUEMESH_TARGET_VERSION};

struct FailClosedAuthority;

impl UpstreamAuthority for FailClosedAuthority {
    fn submit_delegation(
        &mut self,
        _: &personal_agent_core::service::DelegationRequest,
    ) -> Result<personal_agent_core::service::DelegationRecord, personal_agent_core::service::ServiceError> {
        Err(personal_agent_core::service::ServiceError::Unauthorized { reason: "no live authority".into() })
    }
    fn verify_result(&mut self, _: &str) -> Result<personal_agent_core::service::DelegationRecord, personal_agent_core::service::ServiceError> {
        Err(personal_agent_core::service::ServiceError::TaskNotFound { task_id: "none".into() })
    }
    fn cancel_task(&mut self, _: &str) -> Result<personal_agent_core::service::DelegationRecord, personal_agent_core::service::ServiceError> {
        Err(personal_agent_core::service::ServiceError::TaskNotFound { task_id: "none".into() })
    }
    fn snapshot_session(&self, _: &str) -> Result<personal_agent_core::service::SessionSnapshot, personal_agent_core::service::ServiceError> {
        Err(personal_agent_core::service::ServiceError::SessionNotFound { session_id: "none".into() })
    }
    fn events_since(&self, _: &str, _: u64) -> Result<Vec<personal_agent_core::service::DelegationRecord>, personal_agent_core::service::ServiceError> {
        Err(personal_agent_core::service::ServiceError::SessionNotFound { session_id: "none".into() })
    }
}

fn main() {
    assert_eq!(CUEMESH_TARGET_VERSION, "0.19.0");
    assert_eq!(CUEMESH_READINESS_TARGET_VERSION, "0.20.0");
    assert_eq!(personal_agent_core::voice::normalize_asr_transcript("cue mesh"), "CueMesh");
    let readiness = personal_agent_core::readiness::project_first_run_readiness(
        r#"{"local_discovery":null,"runtimes":[]}"#,
    ).expect("declared runtime snapshot");
    assert_eq!(readiness.state, personal_agent_core::readiness::ReadinessState::UnsupportedSnapshot);
    let catalog = personal_agent_core::readiness::project_model_catalog(
        r#"{"agents":[{"agent":"agent-personal","default_model":"model-1","models":["model-1"],"efforts":["medium"],"tiers":["standard"]}]}"#,
    ).expect("catalog snapshot");
    let opts = personal_agent_core::readiness::project_agent_run_options(
        "agent-personal",
        r#"{"models":["model-1"],"efforts":["medium"],"tiers":["standard"]}"#,
    ).expect("run options snapshot");
    let sel = personal_agent_core::readiness::RuntimeSelection {
        agent_id: "agent-personal".into(),
        model: None,
        effort: Some("MEDIUM".into()),
        tier: Some("standard".into()),
    }
    .normalize(None, Some(&catalog), Some(&opts))
    .expect("selection normalized");
    assert_eq!(sel.model.as_deref(), Some("model-1"));
    assert_eq!(sel.effort.as_deref(), Some("medium"));
    let mut kv = personal_agent_core::kv_cache::KvCacheEngine::new();
    let lane = kv.lane_or_create("consumer");
    assert!(lane.should_emit_text_block("ui", "state-1"));
    assert!(!lane.should_emit_text_block("ui", "state-1"));
    let goal = Goal {
        id: "goal-daily-brief".into(),
        scope: "calendar.read".into(),
        active: true,
        allow_proactive: true,
    };
    let trigger = Trigger {
        id: "trig-1".into(),
        goal_id: goal.id.clone(),
        idempotency_key: "idem-1".into(),
        requested_scope: goal.scope.clone(),
        actionable: true,
    };
    assert_eq!(evaluate(&goal, &trigger).decision, Decision::ProposeDelegation);
    let revisioned = RevisionedGoal { goal: goal.clone(), revision: 2 };
    let stale = RevisionedTrigger { trigger: trigger.clone(), target_revision: 1, evidence: None };
    assert_eq!(evaluate_revisioned(&revisioned, &stale).decision, Decision::NoAction);

    let refs = UpstreamReferences {
        goal: goal.id.clone(),
        session: "sess-1".into(),
        task: None,
        receipt: None,
    };
    assert_eq!(refs.task, None);
    assert_eq!(TaskPhase::Idle, TaskPhase::Idle);

    let mut config = HttpAdapterConfig::loopback("http://127.0.0.1:4310", "agent-personal", "candidate-token");
    config.notification = NotificationMode::Silent;
    let authority = CueMeshHttpAuthority::new(config).expect("loopback config validates");
    assert!(format!("{authority:?}").contains("[redacted]"));

    let mut service = PersonalAgentService::new(FailClosedAuthority);
    assert!(service.handle_trigger(&goal, "sess-1", &trigger).is_err());
    println!("clean consumer verified against candidate SDK");
}
'''


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--artifact", required=True)
    parser.add_argument("--checksums", required=True)
    parser.add_argument("--source-commit", required=True)
    args = parser.parse_args()

    archive = Path(args.artifact)
    if not archive.is_file():
        raise SystemExit(f"missing artifact: {archive}")
    lines = Path(args.checksums).read_text(encoding="utf-8").splitlines()
    matches = []
    for line in lines:
        parts = line.split(maxsplit=1)
        if len(parts) == 2 and parts[1].strip().lstrip("*") == archive.name:
            matches.append(parts[0])
    if len(matches) != 1:
        raise SystemExit(f"expected exactly 1 checksum entry for {archive.name}, found {len(matches)}")
    expected = matches[0]
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    if digest != expected:
        raise SystemExit(f"checksum mismatch: {digest} != {expected}")

    with tarfile.open(archive, "r:gz") as tar:
        members = tar.getnames()
        root = members[0].split("/")[0]
        match = TAG_RE.match("v" + root.removeprefix("personal-agent-core-"))
        if not match:
            raise SystemExit(f"unexpected archive root: {root}")
        version = match.group(1)
        provenance_file = tar.extractfile(f"{root}/SOURCE_PROVENANCE.json")
        if provenance_file is None:
            raise SystemExit("missing source provenance")
        provenance = json.load(provenance_file)
        if (
            provenance.get("source_commit") != args.source_commit
            or provenance.get("sdk_version") != version
            or provenance.get("candidate") != "v" + root.removeprefix("personal-agent-core-")
            or provenance.get("published") is not False
        ):
            raise SystemExit("source provenance does not match the requested unpublished candidate")
        with tempfile.TemporaryDirectory(prefix="pa-consumer-") as tmp:
            tar.extractall(tmp, filter="data")
            sdk = Path(tmp) / root / "crates/personal-agent-core"
            consumer = Path(tmp) / "consumer"
            (consumer / "src").mkdir(parents=True)
            (consumer / "Cargo.toml").write_text(
                "[package]\n"
                "name = \"clean-consumer\"\n"
                "version = \"0.0.0\"\n"
                "edition = \"2024\"\n\n"
                "[dependencies]\n"
                f"personal-agent-core = {{ path = \"{sdk.as_posix()}\", default-features = false, features = [\"http-adapter\", \"voice\", \"kv-cache\"] }}\n",
                encoding="utf-8",
            )
            (consumer / "src/main.rs").write_text(MAIN_RS, encoding="utf-8")
            toolchain = Path(tmp) / root / "rust-toolchain.toml"
            if not toolchain.is_file():
                raise SystemExit(f"missing pinned rust-toolchain.toml in staged archive: {toolchain}")
            shutil.copyfile(toolchain, consumer / "rust-toolchain.toml")
            subprocess.check_call(["cargo", "run", "--offline"], cwd=consumer)
            print(f"clean consumer verified for {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
