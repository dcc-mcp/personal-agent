# SDK consumer guide

`personal-agent-core` is a dependency-free Rust library crate. It is a
**candidate distribution** for SkyDive packaging validation, not a published
crates.io release or a claim of live CueMesh compatibility.

## Version compatibility

| SDK version | CueMesh target | Contract status | Live authority acceptance |
|---|---|---|---|
| `0.1.0-candidate.1` | `0.18.0` (`CUEMESH_TARGET_VERSION`) | Feature-selective policy, projection, `UpstreamAuthority` service facade, and opt-in loopback HTTP adapter | **Not verified**. Tests use in-process protocol-simulation loopback servers, not an official released CueMesh binary. |
| Future `0.19.x` | `0.19.0` | Blocked on the released CueMesh 0.19.0 interface, exact live revision/authorization/restart/notification verification, CI and release gates | **Not started**. Do not treat `0.19.0` as supported until the upstream release and live acceptance pass. |

No crates.io version of `personal-agent-core` is published yet. The candidate
source artifact is distributed as a tagged source checkout with a SHA-256
manifest; it is explicitly marked `publish = false` in its package manifest.

## Features

| Feature | Contents |
|---|---|
| default (none) | `CUEMESH_TARGET_VERSION` metadata only |
| `policy` | Quiet-by-default product decision and revisioned trigger evaluation |
| `projection` | Upstream identity references and surface projection views |
| `service` | Thin `UpstreamAuthority` service facade plus `cli` / `panel` disposable client adapters (`policy`, `projection`) |
| `http-adapter` | Opt-in synchronous HTTP/1.1 authority adapter restricted to loopback endpoints (`service`) |

No feature starts a daemon, scheduler, task executor, or CLI program. Execution
and permission authority remain exclusively in CueMesh.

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
    assert_eq!(CUEMESH_TARGET_VERSION, "0.18.0");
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
