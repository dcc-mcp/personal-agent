# SDK consumer guide

`personal-agent-core` is a dependency-free Rust library crate targeting the
released CueMesh `v0.19.0` authority contract. Crate packaging remains
unpublished (`publish = false`) until SDK-level acceptance and release gates
pass.

## Version compatibility

| SDK version | CueMesh target | Contract status | Live authority acceptance |
|---|---|---|---|
| Current `main` (`0.1.0`, `publish = false`) | `0.19.0` (`CUEMESH_TARGET_VERSION`) | Feature-selective policy, projection, `UpstreamAuthority` service facade, and opt-in loopback HTTP adapter consuming `v0.19.0` schedule revision, stale-write guard, and notification policy contracts | Upstream CueMesh `v0.19.0` passed real HTTP verification (release commit `a6ddb7aa`, workflow `52960936658`). Repository loopback tests remain in-process protocol simulations; SDK-level live acceptance and release gates remain open before publishing. `retire`/`forget` wire compatibility with the released authority is unverified live: the `v0.19.0` memory-update handler accepts only `remember`, `forget`, and `topic` actions and treats `forget` content as a keyword rather than a record ID, so empty-content retirement and record-targeted forget require upstream contract alignment. |
| Legacy or undeclared servers | `0.18.0` (or undeclared) | Unconditional reads/writes/runs remain available where supported. Conditional `expected_revision` writes perform a read-only preflight first: legacy `0.18.0`, `features.schedule_expected_revision = false`, and undeclared servers with no numeric schedule `revision` evidence (empty list or missing `revision`) fail closed with `ServiceError::UnsupportedCapability` (`applied_id: None`) without sending a `POST`. Undeclared servers whose existing schedule records expose numeric `revision` values pass preflight, send the conditional `POST`, and may return `ServiceError::RevisionConflict` instead of `UnsupportedCapability`. | Not supported for conditional schedule revision or stale-write protection unless runtime capability or numeric `revision` fallback evidence is present. |

No crates.io version of `personal-agent-core` is published yet. The candidate
source artifact is distributed as a tagged source checkout with a SHA-256
manifest; it is explicitly marked `publish = false` in its package manifest.

## Features

| Feature | Contents |
|---|---|
| default (none) | `CUEMESH_TARGET_VERSION` metadata only |
| `policy` | Quiet-by-default product decision and revisioned trigger evaluation |
| `projection` | Upstream identity references and surface projection views |
| `memory` | Provenance-aware recall explanations and user correction/retirement/forget payload construction |
| `readiness` | Provider-neutral first-run runtime/model readiness projection over read-only CueMesh `v0.20.0` `GET /api/v1/runtimes` snapshots |
| `service` | Thin `UpstreamAuthority` service facade plus `cli` / `panel` disposable client adapters (`policy`, `projection`) |
| `http-adapter` | Opt-in synchronous HTTP/1.1 authority adapter restricted to loopback endpoints (`service`, `memory`) |

No feature starts a daemon, scheduler, task executor, or CLI program. Execution
and permission authority remain exclusively in CueMesh.

## First-run readiness projection

`readiness::project_first_run_readiness` consumes a `GET /api/v1/runtimes`
snapshot from CueMesh `v0.20.0` and returns `FirstRunReadiness` with a
provider-neutral `ReadinessState` (`Ready`, `Checking`, `SetupNeeded`,
`NoRuntime`, or `UnsupportedSnapshot`). The `local_discovery.runtimes`
`availability` strings (`available`, `checking`, `needs_login`,
`needs_configuration`, `needs_verification`, `unavailable`, `missing`) are
preserved verbatim so a UI can distinguish setup, login, verification, and
offline states without scraping account data. `CueMeshHttpAuthority::first_run_readiness`
calls the same endpoint read-only; `refresh = true` asks the upstream service
to start its bounded local re-probe (`GET /api/v1/runtimes?refresh=true`) and
still starts no session or prompt. Payloads without `local_discovery` fail closed
as `UnsupportedSnapshot`, and synthetic fixtures are clearly separated from
actual upstream readiness.

## Provenance-aware memory recall and correction

`memory::evaluate_recall` decides whether a caller-supplied candidate may be
recalled in an exact `(account_id, project_id, agent_id)` scope. It returns a
user-visible `RecallExplanation` carrying the source reference, timestamp,
sharing policy, and scope; observations and transient conversation evidence are
never promoted to durable facts, retired or superseded candidates never
resurface, raw secret strings are rejected, and a task-bound current-goal
candidate must carry a task revision matching the current authoritative task
revision; revision-less task-bound goals fail closed. Unbound preferences stay
eligible without a task revision.

`CueMeshHttpAuthority::correct_memory` validates a `CorrectionRequest` and,
after a read-only runtime preflight requiring
`features.memory_id_bound_mutations = true` and a numeric `memory_revision`,
forwards a `correct`, `retire`, or `forget` update to the upstream memory
endpoint. Success requires a positive `invalidated` or `removed` count plus an
authoritative receipt echoing the requested `applied_id`, `action`, and the
expected post-mutation `revision` (`memory_revision + 1` from preflight);
missing, zero, or mismatched proof fails closed with
`ServiceError::UnsupportedCapability` and never presents the requested target
ID as applied. Sharing is carried
verbatim and never widened; retire/forget requests cannot carry replacement
content. Durable storage, conflict resolution, and authorization remain with
the upstream authority. Released CueMesh `v0.19.0` does not advertise this
capability, so all three actions fail closed before any mutation `POST` and no
ID is translated to a keyword (see the version compatibility table). Keep the
`#21` acceptance open until an upstream identity contract and a real disposable
cross-client readback exist.

## Install from a candidate source artifact

Candidate releases stay in **draft** status while unpublished. Authorized
consumers with repository access can download the tarball and `SHA256SUMS.txt`
without publishing the release:

```sh
gh release download v0.1.0-candidate.1 \
  --repo dcc-mcp/personal-agent \
  --pattern "personal-agent-core-*.tar.gz" \
  --pattern "SHA256SUMS.txt"
```

External consumers without repository write access should request those two
files from a maintainer through an authorized channel rather than publishing the
draft early. Verify the digest before extracting, then depend on the unpacked
path from a clean Rust workspace:

```sh
sha256sum -c SHA256SUMS.txt && tar -xzf personal-agent-core-0.1.0-candidate.1.tar.gz
```

```toml
[dependencies]
personal-agent-core = { path = "personal-agent-core-0.1.0-candidate.1/crates/personal-agent-core", features = ["http-adapter"] }
```

For a registry dependency, replace this entry with the approved immutable
version once the normal release path publishes it.

## Use from a clean consumer

```rust
use personal_agent_core::http_adapter::{HttpAdapterConfig, NotificationMode};
use personal_agent_core::policy::{Decision, Goal, Trigger, evaluate};
use personal_agent_core::{CUEMESH_TARGET_VERSION, http_adapter::CueMeshHttpAuthority};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(CUEMESH_TARGET_VERSION, "0.19.0");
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

    // Identity and token are supplied by the caller; no account is contacted here.
    let mut config = HttpAdapterConfig::loopback(
        "http://127.0.0.1:4310",
        "agent-personal",
        std::env::var("CUEMESH_BEARER_TOKEN")?,
    );
    config.notification = NotificationMode::Silent;
    let authority = CueMeshHttpAuthority::new(config)?;
    let _ = authority; // Pass to PersonalAgentService when integrating upstream.
    Ok(())
}
```

`CueMeshHttpAuthority::new` only validates configuration and stores the
caller-supplied token; it does not contact CueMesh. Submitting a run requires an
explicitly configured loopback authority with a valid bearer token. A real
integration must use the released upstream contract and pass the live
authority, revision, restart and notification acceptance before being called
production-ready.
