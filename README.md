# Personal Agent

A Rust-first personal assistant policy and projection library designed to
consume [CueMesh](https://github.com/dcc-mcp/cuemesh) orchestration and
authorization. CueMesh remains the sole scheduler, executor, event stream,
durable store, memory, and permission authority; this repository provides no
second scheduler, grant store, task executor, daemon, or CLI executable.

**Status: targets released CueMesh `v0.19.0`; crate packaging remains
unpublished (`publish = false`) until SDK release gates pass.**
The HTTP contract target is released CueMesh **0.19.0**
(`CUEMESH_TARGET_VERSION`, release commit `a6ddb7aa`, release workflow
`52960936658`). Upstream CueMesh `v0.19.0` passed real HTTP verification across
two independent clients, pause-to-stale automatic schedule rejection, historical
receipt vs. current notification freshness, runtime identity distinction, and
invalid identity rejection. Legacy CueMesh `0.18.0`, authorities reporting
`features.schedule_expected_revision = false`, and undeclared servers without
numeric schedule `revision` evidence fail closed with
`ServiceError::UnsupportedCapability` before any conditional schedule `POST`
(undeclared servers whose existing schedule records expose numeric `revision`
values pass preflight and may return `ServiceError::RevisionConflict`).

## What is implemented

- `personal-agent-core`, a dependency-free, feature-selective Rust library:
  - default (no features): target version metadata (`CUEMESH_TARGET_VERSION = "0.19.0"`);
  - `policy`: quiet-by-default product decisions, revisioned goals and
    release-watch evidence evaluation;
  - `projection`: upstream identity references and surface views;
  - `voice`: surface-neutral speech/text conditioning and live-call contracts;
  - `memory`: provenance-aware recall and correction contracts;
  - `service`: thin `UpstreamAuthority` facade with two disposable client
    adapters (`cli`, `panel`);
  - `readiness`: provider-neutral first-run runtime readiness, unified model
    catalog (`GET /api/v1/models/catalog`), agent run-options
    (`GET /api/v1/agents/{id}/run-options`), and upstream-only
    `RuntimeSelection` validation/normalization projections over read-only
    CueMesh endpoints (`discovery_pending`, `local_discovery.runtimes`,
    `runtimes[].entrypoints`, `installed_commands`, `default_agent_id`); no
    session launch, hardcoded model lists, account access, credential storage,
    or scheduler;
  - `kv-cache`: zero-dependency, provider-neutral 4-modality (text, image,
    audio, video) prompt/prefix KV-cache coordination, keyframe-priority
    hysteresis compaction, audio delta cursors, and bounded LRU tile
    deduplication (`PrefixKvLane`, `KvCacheEngine`, `ContentLruCache`);
  - `http-adapter`: opt-in synchronous HTTP/1.1 adapter restricted to loopback
    CueMesh `v0.19.0` personal, schedule-revision, notification, user-task,
    discovery, subagent, and memory endpoints with fail-closed capability
    negotiation before conditional schedule `POST` (legacy `0.18.0`, explicit
    `false`, or undeclared servers without numeric `revision` evidence return
    `UnsupportedCapability`; numeric `revision` records allow the conditional
    request, which may return `RevisionConflict`). Also exposes read-only
    `first_run_readiness(refresh)`, `model_catalog(agent_id, refresh)`, and
    `agent_run_options(agent_id)` fetchers (with graceful `Ok(None)` on HTTP
    `404` when talking to older CueMesh releases).
- Deterministic CI on Ubuntu and Windows plus local `vx just check` covering
  each feature combination and the full workspace.
- Versioned **unpublished** source candidate artifacts from pull requests or
  manual workflow runs. The archive records the exact Git commit and SHA-256
  provenance, and independent clean consumer profiles link the selected features from the
  native Cargo package on Windows and Ubuntu. It includes MIT license and crate
  README, exact package checksums and source provenance. `publish = false`
  remains set until SDK-level live acceptance and release gates pass.

## What is not verified in this repository

- The default local suites use in-process protocol-simulation servers, not a
  released authority. An opt-in SDK test against a checksum-verified released
  CueMesh `v0.20.0` with a synthetic ACP runtime has verified two-client
  schedule revision, stale-trigger refusal, invalid identity denial, and
  successful deduplicated silent task receipt. It does not qualify all
  `0.20.0` contracts; declared-runtime readiness remains unsupported when
  upstream returns `local_discovery: null`, and restart/historical notification
  and native product integration acceptance remain separate.
- Live SDK-level acceptance and consumer verification for `#11` remain the gate
  before removing `publish = false` and shipping the first crate release.
- No crate has been published to crates.io and no first release has shipped.
  Release Please manifests are preparation only; publishing requires exact
  review, CI, artifact integrity, and SDK acceptance.

## Consuming the SDK

See [SDK consumer guide](docs/sdk-consumer.md) for the compatibility table,
checksum-verified source install, feature selection, and a clean-consumer
example. Development uses the pinned Rust toolchain and VX/just:

```sh
vx just check
```

See [architecture and acceptance](docs/architecture.md) for boundaries and
readiness gates. MIT licensed.
