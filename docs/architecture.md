# Architecture and readiness

The initial crate is a dependency-free candidate contract for optional product
policy and client projections. It is not an implementation of the CueMesh
protocol and does not advertise a working adapter.

## Boundaries

- Personal Agent owns product policy such as preferences, goals and whether
  a proactive suggestion should be proposed. A policy decision is not
  authorization. Quiet/no action is the default.
- CueMesh 0.18.0 is the target for the integration adapter and is the sole
  scheduler, executor, event stream, durable store, memory and permission
  authority. Use its published interface and upstream-issued identities.
- Independent client surfaces consume shared references and projections.
  Displayed state must not manufacture execution, permissions or receipts.
- Future service admission must authenticate and scope the caller, use
  upstream cancellation/reconnection/idempotency semantics, and preserve
  durable outcomes. No host-specific runtime or automatic model access is
  provided by this scaffold.

## Feature-selective contracts

| Cargo feature | Candidate local contract |
|---|---|
| none (default) | Target upstream version metadata only |
| policy | Quiet-by-default product decision and scoped trigger evaluation |
| projection | Upstream identity references and surface projection views |
| service | Thin service facade over `UpstreamAuthority` plus two disposable client adapters (`cli`, `panel`) |
| http-adapter | Opt-in synchronous HTTP/1.1 loopback adapter implementing `UpstreamAuthority` against CueMesh `v0.18.0` personal, user-task, discovery (`agents`/`runtimes`/`bots`), subagent (`assign`/`children`/`cancel`), and memory update endpoints (zero extra dependencies) |

No default feature can launch a live task, contact an account, configure a
model, or enable permissions. When the opt-in `http-adapter` feature is
explicitly enabled and configured with a loopback URL and bearer token,
`CueMeshHttpAuthority` can send `POST /api/v1/personal/{agent_id}/runs` and
related control/read/discovery/subagent requests to that loopback server.
Acceptance tests in `service_acceptance.rs` use an isolated in-memory fixture
authority. Tests in `http_adapter_loopback.rs` and
`product_acceptance_loopback.rs` use in-process **protocol-simulation loopback
servers** rather than an official `cuemesh-v0.18.0` binary; live binary
end-to-end verification and the Desktop native host consumer stage remain
separate gates before claiming live integration readiness. The crate is marked
unpublished until live integration is verified. No release publishing workflow
is enabled.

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
