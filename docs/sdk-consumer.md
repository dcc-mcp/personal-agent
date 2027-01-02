# SDK consumer guide

`personal-agent-core` is a dependency-free Rust library crate targeting the
released CueMesh `v0.19.0` authority contract. Crate packaging remains
unpublished (`publish = false`) until SDK-level acceptance and release gates
pass.

## Version compatibility

| SDK version | CueMesh target | Contract status | Live authority acceptance |
|---|---|---|---|
| Current `main` (`0.1.0`, `publish = false`) | `0.19.0` (`CUEMESH_TARGET_VERSION`) | Feature-selective policy, projection, `UpstreamAuthority` service facade, and opt-in loopback HTTP adapter consuming `v0.19.0` schedule revision, stale-write guard, and notification policy contracts | Upstream CueMesh `v0.19.0` passed real HTTP verification (release commit `a6ddb7aa`, workflow `52960936658`). Repository loopback tests remain in-process protocol simulations; SDK-level live acceptance and release gates remain open before publishing. `retire`/`forget` wire compatibility with the released authority is unverified live: the `v0.19.0` memory-update handler accepts only `remember`, `forget`, and `topic` actions and treats `forget` content as a keyword rather than a record ID, so empty-content retirement and record-targeted forget require upstream contract alignment. |
| Current source acceptance (unpublished) | `0.20.0` (released commit `992b48e0`) | Two SDK clients share schedule revision, stale-trigger refusal, invalid identity rejection, a completed synthetic ACP run, same task/run receipt on idempotent replay and silent successful outcome. Declared-runtime `local_discovery: null` is correctly `UnsupportedSnapshot`. | Windows released archive SHA-256 `298426d8763201bf41a11539e1cc1e9a010d7b32796ede7cf6d07391a6c8f7c1`; opt-in live test passed in a disposable Git workspace. Does not establish full first-run local discovery, memory mutation, historical notification or restart acceptance. |
| Legacy or undeclared servers | `0.18.0` (or undeclared) | Unconditional reads/writes/runs remain available where supported. Conditional `expected_revision` writes perform a read-only preflight first: legacy `0.18.0`, `features.schedule_expected_revision = false`, and undeclared servers with no numeric schedule `revision` evidence (empty list or missing `revision`) fail closed with `ServiceError::UnsupportedCapability` (`applied_id: None`) without sending a `POST`. Undeclared servers whose existing schedule records expose numeric `revision` values pass preflight, send the conditional `POST`, and may return `ServiceError::RevisionConflict` instead of `UnsupportedCapability`. | Not supported for conditional schedule revision or stale-write protection unless runtime capability or numeric `revision` fallback evidence is present. |

No crates.io version of `personal-agent-core` is published yet. The candidate
source artifact is a versioned archive of one immutable Git tree with a
SHA-256 manifest and `SOURCE_PROVENANCE.json`; its crate remains
`publish = false`. A workflow artifact is not a Git tag, release or registry publication.

## Features

| Feature | Contents |
|---|---|
| default (none) | `CUEMESH_TARGET_VERSION` metadata only |
| `policy` | Quiet-by-default product decision and revisioned trigger evaluation |
| `projection` | Upstream identity references and surface projection views |
| `voice` | Surface-neutral ASR, audio and live-call contracts |
| `memory` | Provenance-aware recall explanations and user correction/retirement/forget payload construction |
| `readiness` | Provider-neutral runtime readiness (`GET /api/v1/runtimes`), model catalog (`GET /api/v1/models/catalog`), agent run-options (`GET /api/v1/agents/{id}/run-options`), and strict upstream-only `RuntimeSelection` validation/normalization |
| `kv-cache` | Zero-dependency 4-modality (text, image, audio, video) prompt/prefix KV-cache coordination, keyframe-priority hysteresis compaction, audio cursors, and bounded LRU tile deduplication |
| `service` | Thin `UpstreamAuthority` service facade plus `cli` / `panel` disposable client adapters (`policy`, `projection`) |
| `http-adapter` | Opt-in synchronous HTTP/1.1 authority adapter restricted to loopback endpoints (`service`, `memory`, `readiness`) |

No feature starts a daemon, scheduler, task executor, or CLI program. Execution
and permission authority remain exclusively in CueMesh.

## Final voice input provenance (local typed contract)

The opt-in `voice_provenance` module defines a `FinalSpeechSegment` for a
caller-owned utterance ID and actual modality/source. Capture provider-original
final text before applying a glossary. Provider, model, requested/detected
language and confidence remain optional facts; the SDK does not infer them.
Interim recognition and duplicate final utterances within one composed draft
are refused. `UserInputPart` separates typed text from recognized speech, and
`effective_turn_text` joins exact user-approved parts including explicit
separators. Only call `apply_user_edit` after an explicit user edit or confirmed
suggestion. Names, commands, numbers, paths and spelling are never silently
rewritten by this API.

Choose `OriginalRetention::DoNotRetain` unless retaining original ASR text is
permitted by the existing conversation policy. `forget_original` removes the
optional original text from this projection, not the independently governed
user message. These types neither capture audio nor persist or transmit
transcripts. They deliberately do not implement `Debug` for text-bearing values.
Do not place original transcript text in runtime prompt metadata or diagnostic
logs. The upstream turn identity, authenticated scope, data-only projection,
retention/deletion and restart readback must be verified before adding a wire
adapter. A queued draft must retain only its own captured provenance and
revision, never borrow the active composer when replayed after a thread switch.
No provider, glossary model or cross-device integration is claimed.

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

`readiness::project_model_catalog`, `readiness::project_agent_run_options`,
and `readiness::normalize_runtime_selection` project read-only model catalog
and run-options snapshots and validate caller selections (`agent_id`, `model`,
`effort`, `tier`) strictly against upstream CueMesh evidence with zero
hardcoded vendor allow-lists. On `CueMeshHttpAuthority`, `model_catalog` and
`agent_run_options` return `Ok(None)` gracefully on HTTP `404` when talking to
older CueMesh releases while failing closed on authentication, transport, or
schema errors.

## 4-modality prompt/prefix KV-cache

The opt-in `kv-cache` feature (`personal_agent_core::kv_cache`) provides
provider-neutral, zero-dependency primitives for text prefix pinning and
repeating context-block deduplication, image perceptual-hash deduplication and
keyframe-priority hysteresis batch compaction, monotonic audio delta cursors
with raw-clip deduplication, and bounded LRU filmstrip/video tile deduplication
(`PrefixKvLane`, `KvCacheEngine`, `ContentLruCache`, `KvLaneConfig`).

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

## Checked schedule enable and pause

`CueMeshHttpAuthority::set_schedule_enabled_checked(id, expected_revision,
enabled)` reads the existing schedule configuration, including the explicit
nullable `target_dcc`, and submits only an enabled-state change using the same
revision-checked save endpoint. It confirms the returned ID, name, cron, prompt,
target, enabled state and exact resulting revision. A validated no-op returns the
unchanged observed revision without a POST.
An unsupported or incomplete preflight sends no write. A mismatched successful
HTTP receipt carries `applied_id`; inspect the authority before retrying. The
SDK adds no schedule storage or executor. Consumers should use the same
existing authorized CueMesh endpoint and must not route a durable pause through
local call-stop or legacy reminder actions.

## Native Cargo package candidate

The same unpublished candidate workflow verifies a native
`personal-agent-core-<version>.crate` built from the checksum-verified source
archive by `cargo package --locked --offline`. The package must include its MIT
license and crate README, match the source version and feature graph, and be
library-only with `publish = false`. The crate-local `LICENSE` must be identical
to the repository license. No registry call or new release tag is made.

The existing Ubuntu artifact retains its name; the Windows artifact has the
`-windows` suffix. Each includes the `.crate`, `PACKAGE_SHA256SUMS.txt`, and
`PACKAGE_PROVENANCE.json`, linking the package digest to the same original
source archive SHA-256 and Git commit. Verify both digests and the requested
version before extracting the `.crate`; consume the extracted directory by an
exact path/version dependency (`version = "=0.1.0"` for the current candidate).

Independent clean consumers compile and run with separate offline Cargo locks:

- Desktop native voice bridge profile: `voice` only.
- SkyDive Personal Agent profile: `voice` + `http-adapter` (including read-only
  readiness/model projections and goal policy).
- Combined optional-feature regression: `voice` + `http-adapter` + `kv-cache`,
  both from the source archive and native Cargo package.

These profiles prove the crate links and exposes the expected API without a
new process, not that the actual product dependency graphs, CueMesh host
versions, signed product runtime, real readiness, or durable task resumption
have passed. SkyDive and Desktop each must pin the immutable accepted candidate,
verify their complete locks/sources and exercise their existing authenticated
CueMesh integration separately before making a registry or product release.

## Install from a candidate source artifact

Pull-request and manual **SDK candidate** workflow runs stage a source
archive using the version in the reviewed workspace and a unique run label,
then verify an independent clean consumer before uploading an Actions
artifact. Nothing is uploaded to a release or crates.io by this job.
Download the artifact from the exact successful workflow run:

```sh
gh run download RUN_ID \
  --repo dcc-mcp/personal-agent \
  --name personal-agent-source-candidate-RUN_ID
sha256sum -c SHA256SUMS.txt
tar -xzf personal-agent-core-0.1.0-candidate.RUN_ID.tar.gz
```

Read `SOURCE_PROVENANCE.json` in the archive and compare its `source_commit`
against the reviewed commit. The label is not a release tag; registry
publishing remains disabled. The separate candidate-tag workflow may attach
the same five verified files to an approved draft release without publishing
it: the source archive and SHA-256 manifest, native `.crate`, its SHA-256
manifest and `PACKAGE_PROVENANCE.json`. The package provenance must link the
actual source archive and native crate digests to the exact candidate tag and
commit. Existing published releases are not replaced; the candidate draft may
be restaged. No registry upload is performed.

```toml
[dependencies]
personal-agent-core = { path = "personal-agent-core-0.1.0-candidate.RUN_ID/crates/personal-agent-core", default-features = false, features = ["http-adapter", "voice"] }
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

## Released authority acceptance (opt-in)

The default Cargo matrix is offline; it does not start an authority or
contact any account. The ignored `released_cuemesh_020_two_client_sdk_contract`
test is only for a separately started, disposable **released v0.20.0**
service. Verify the official Windows archive digest from the compatibility
table, extract without installing it, and use a fresh home, manifest directory,
database, and loopback port. Configure only an agent named
`sdk-compat-fixture` with a zero-network synthetic ACP runtime (the existing
Desktop [ACP test fixture](https://github.com/dcc-mcp/dcc-mcp-desktop/blob/63eaefa6e5a4f7d3f6f5552e5a19dab0815e4852/scripts/tests/fixtures/desktop-e2e-acp-fixture.mjs)
is sufficient). Bind its working directory to a fresh Git checkout containing
only a synthetic commit; this preserves normal upstream workspace admission.
Do not inherit provider credentials or use a personal session.

Set `PERSONAL_AGENT_DISPOSABLE_AUTHORITY=0.20.0`,
`PERSONAL_AGENT_FIXTURE_ORIGIN` to the isolated loopback origin, and
`PERSONAL_AGENT_FIXTURE_TOKEN` to the disposable test token, then run:

```sh
cargo test -p personal-agent-core --features http-adapter --locked \
  --test released_cuemesh_020 released_cuemesh_020_two_client_sdk_contract -- --ignored --exact --nocapture
```

The test requires an empty schedule store and mutates only the disposable
fixture. Stop that service after the test.

For `released_cuemesh_020_schedule_enable_preserves_config`, start a different
fresh disposable authority with the same synthetic agent and isolated settings.
Seed precisely two disabled personal schedules through `POST
/api/v1/personal/sdk-compat-fixture/schedules`: IDs `sdk-targeted` and
`sdk-unbound`, valid far-future cron (e.g. `0 0 1 1 *` if not January 1),
nonempty name/prompt, explicit targets `"blender"` and `null` respectively,
and initial revision 1. No task execution or real account is needed. Set the
fixture variables for this new authority and run only the seeded test:

```sh
cargo test -p personal-agent-core --features http-adapter --locked \
  --test released_cuemesh_020 released_cuemesh_020_schedule_enable_preserves_config -- --ignored --exact --nocapture
```

Stop the second service after the test. Do not run both ignored tests in one
store; their required initial schedule states are mutually exclusive. Neither
fixture replaces product, account, restart, or release gates.
