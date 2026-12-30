# Personal Agent

A Rust-first personal assistant policy service and SDK, designed to consume
[CueMesh](https://github.com/dcc-mcp/cuemesh) orchestration and authorization.

**Status: foundational contract scaffold, not a usable service or SDK release.**
The target upstream contract is CueMesh **0.18.0**. This repository does not
yet connect to a running service, expose a network endpoint, or run an agent.

Personal Agent will own product-level preferences, goals, proactive decisions,
and multi-client projections. CueMesh remains the only orchestration,
execution, event, memory, persistence, and permission authority. There is no
second scheduler, grant store, task executor, or host-specific dependency here.

## Development

Use the pinned Rust toolchain and VX/just:

```sh
vx just check
```

The dependency-free `personal-agent-core` crate builds with no optional
features by default. `policy` and `projection` remain independent type
contracts, and `service` adds the thin `UpstreamAuthority` service facade with
two disposable client adapters (`cli`, `panel`) exercised against test-only
fixtures; enabling them does not connect to a live runtime or network service.

See [architecture and acceptance](docs/architecture.md). MIT licensed.
