# Personal Agent

A Rust-first personal assistant policy and projection library designed to
consume [CueMesh](https://github.com/dcc-mcp/cuemesh) orchestration and
authorization. CueMesh remains the sole scheduler, executor, event stream,
durable store, memory, and permission authority; this repository provides no
second scheduler, grant store, task executor, daemon, or CLI executable.

**Status: candidate SDK packaging for SkyDive, not a production release.**
The implemented HTTP contract target is CueMesh **0.18.0**
(`CUEMESH_TARGET_VERSION`). Compatibility with the upcoming CueMesh 0.19.0 is
**not claimed**: the released 0.19.0 authority and live goal revision,
authorization, restart, and notification acceptance remain open gates.

## What is implemented

- `personal-agent-core`, a dependency-free, feature-selective Rust library:
  - default (no features): target version metadata only;
  - `policy`: quiet-by-default product decisions, revisioned goals and
    release-watch evidence evaluation;
  - `projection`: upstream identity references and surface views;
  - `service`: thin `UpstreamAuthority` facade with two disposable client
    adapters (`cli`, `panel`);
  - `http-adapter`: opt-in synchronous HTTP/1.1 adapter restricted to loopback
    CueMesh `v0.18.0` personal, user-task, discovery, subagent, and memory
    endpoints with fail-closed capability negotiation.
- Deterministic CI on Ubuntu and Windows plus local `vx just check` covering
  each feature combination and the full workspace.
- Candidate source distribution (`0.1.0-candidate.1`) with SHA-256 provenance
  and an independent clean-consumer link/call verification. `publish = false`
  remains set until release gates pass.

## What is not verified

- No official released CueMesh binary is launched by the tests. The loopback
  suites use in-process **protocol-simulation servers**, so they do not prove
  live upstream compatibility or production readiness.
- Live multi-client goal revision, authorization, restart, and notification
  freshness acceptance against released CueMesh 0.19.0 is tracked in
  `#11` and is a required gate before a usable persistent-goal release.
- No crate has been published to crates.io and no first release has shipped.
  Release Please manifests are preparation only; publishing requires exact
  review, CI, artifact integrity, and upstream compatibility.

## Consuming the candidate SDK

See [SDK consumer guide](docs/sdk-consumer.md) for the compatibility table,
checksum-verified source install, feature selection, and a clean-consumer
example. Development uses the pinned Rust toolchain and VX/just:

```sh
vx just check
```

See [architecture and acceptance](docs/architecture.md) for boundaries and
readiness gates. MIT licensed.
