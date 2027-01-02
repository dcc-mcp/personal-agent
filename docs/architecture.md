# Architecture and readiness

`personal-agent-core` is a dependency-free Rust contract library for optional
product policy and client projections targeting released CueMesh `v0.19.0`.
CueMesh remains the sole scheduler, executor, durable store, event stream,
memory, and permission authority.

## Boundaries

- Personal Agent owns product policy such as preferences, goals and whether
  a proactive suggestion should be proposed. A policy decision is not
  authorization. Quiet/no action is the default.
- CueMesh 0.19.0 is the released target for the integration adapter and is the
  sole scheduler, executor, event stream, durable store, memory and permission
  authority. Use its published interface and upstream-issued identities.
  Legacy CueMesh 0.18.0, authorities reporting
  `features.schedule_expected_revision = false`, and undeclared authorities
  without numeric schedule `revision` records fail closed with
  `ServiceError::UnsupportedCapability` before any conditional schedule `POST`.
  Undeclared authorities whose existing schedule records expose numeric
  `revision` values (for all records when creating a new ID, or for the target
  schedule) pass preflight and may return `ServiceError::RevisionConflict`.
- Independent client surfaces consume shared references and projections.
  Displayed state must not manufacture execution, permissions or receipts.
- Future service admission must authenticate and scope the caller, use
  upstream cancellation/reconnection/idempotency semantics, and preserve
  durable outcomes. No host-specific runtime or automatic model access is
  provided by this library.

## Feature-selective contracts

| Cargo feature | Candidate local contract |
|---|---|
| none (default) | Target upstream version metadata only |
| policy | Quiet-by-default product decision and scoped trigger evaluation |
| projection | Upstream identity references and surface projection views |
| readiness | Provider-neutral first-run runtime readiness (`GET /api/v1/runtimes`), unified model catalog (`GET /api/v1/models/catalog`), agent run-options (`GET /api/v1/agents/{id}/run-options`), and strict upstream-only `RuntimeSelection` validation/normalization with zero hardcoded vendor allow-lists |
| voice | Zero-dependency surface-neutral voice hygiene, script-drift detection, speech audio conditioning (noise gate + AGC), 32 KiB user Custom Instructions, bounded session-window tracker, and live-call rejection/effort contracts shared by Desktop and Skydive clients |
| memory | Provenance-aware recall gating by account/project/agent scope, `local_only`/`personal_cloud`/`team_shared` policy, user-visible explanation, no observation-only promotion, and typed correction/retire/forget payloads |
| kv-cache | Zero-dependency, provider-neutral 4-modality (text, image, audio, video) prompt/prefix KV-cache coordination, keyframe-priority hysteresis compaction, audio delta cursors, bounded content LRU deduplication, and multi-lane metrics aggregation |
| service | Thin service facade over `UpstreamAuthority` plus two disposable client adapters (`cli`, `panel`) |
| http-adapter | Opt-in synchronous HTTP/1.1 loopback adapter implementing `UpstreamAuthority` against CueMesh `v0.19.0` personal, schedule-revision (`expected_revision`), notification, user-task, discovery (`agents`/`runtimes`/`bots`), subagent (`assign`/`children`/`cancel`), and provenance-scoped memory update endpoints, plus read-only `first_run_readiness(refresh)`, `model_catalog(agent_id, refresh)`, and `agent_run_options(agent_id)` fetchers with graceful `Ok(None)` on HTTP `404` for older CueMesh releases (zero extra dependencies; fails closed with `UnsupportedCapability` before conditional schedule `POST` on legacy `v0.18.0` or authorities lacking capability/numeric-revision evidence; unconditional writes and runs remain allowed) |

## First-run readiness boundary

`readiness::project_first_run_readiness` and `CueMeshHttpAuthority::first_run_readiness`
only classify fields reported by the upstream `GET /api/v1/runtimes` snapshot.
`discovery_pending = true` or `availability = "checking"` yields `Checking`;
otherwise an available entrypoint yields `Ready`, installed-but-unavailable
runtimes yield `SetupNeeded`, and an empty snapshot yields `NoRuntime`.
Snapshots without `local_discovery` yield `UnsupportedSnapshot` instead of being
misread as "no installed runtime". Auto is a recommendation hint derived from
upstream `default_agent_id` and availability, never a silently selected runtime,
and CueMesh remains the sole execution, task, and permission authority. Tests in
`first_run_readiness_loopback.rs` are synthetic protocol fixtures and never
claim real provider readiness; real account, installation, and same-thread
Desktop acceptance remain separate scoped gates.

No default feature can launch a live task, contact an account, configure a
model, or enable permissions. When the opt-in `http-adapter` feature is
explicitly enabled and configured with a loopback URL and bearer token,
`CueMeshHttpAuthority` can send `POST /api/v1/personal/{agent_id}/runs` and
related control/read/discovery/subagent requests to that loopback server.
Acceptance tests in `service_acceptance.rs` use an isolated in-memory fixture
authority. Tests in `http_adapter_loopback.rs` and
`product_acceptance_loopback.rs` use in-process **protocol-simulation loopback
servers** rather than an official CueMesh binary; SDK-level live binary
end-to-end verification and the Desktop native host consumer stage remain
separate gates before enabling crate publishing. The crate stays
`publish = false` until release gates pass.

## Acceptance before readiness

1. Pin and consume the actual released CueMesh interface, then prove an
   authenticated, scoped service adapter with disposable fixtures.
2. Two independent client surfaces must share actual upstream goal, session,
   task and receipt identities; no local duplicate authority.
3. From a goal, exercise trigger, scoped decision, delegation and verified
   result, plus quiet/no-action outcomes.
4. Verify permission denial, cancellation, reconnection and duplicate
   delivery without duplicate execution; separate verified results from
   candidate projections.
5. Document supported targets and run the real client integration before
   enabling a package or release workflow.

Current CI validates the minimal library and both independent feature
configurations on Linux and Windows. There is no native macOS artifact or
host support claim; add the appropriate native gate before advertising or
publishing a supported target. Release Please manifests are preparation
only, not authorization to publish a first release.
