//! Opt-in synchronous HTTP/1.1 authority adapter for CueMesh `v0.19.0`.
//!
//! Targets the isolated loopback personal/user-task and conditional schedule
//! revision endpoints defined by CueMesh `v0.19.0`. Legacy `v0.18.0`,
//! authorities reporting `features.schedule_expected_revision = false`, and
//! undeclared authorities without numeric schedule `revision` records fail
//! closed with `ServiceError::UnsupportedCapability` before any conditional
//! schedule `POST`. Undeclared authorities whose existing schedule records
//! expose numeric `revision` values pass preflight and may return
//! `ServiceError::RevisionConflict`. Unconditional writes and runs remain
//! permitted.
//!
//! Identity-bound memory corrections (`correct`/`retire`/`forget`) require an
//! explicit `features.memory_id_bound_mutations = true` runtime flag, a numeric
//! `memory_revision` preflight, and an authoritative receipt proving the
//! requested target ID, action, and expected post-mutation revision; released
//! CueMesh `v0.19.0` lacks this capability and fails closed before any mutation
//! `POST`.
//!
//! This adapter never mints task/receipt identities, never stores credentials
//! beyond the caller-supplied bearer token, and rejects non-loopback URLs.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use crate::http_wire::{
    JsonValue, LoopbackEndpoint, encode_path_segment, parse_json, send_request,
    validate_header_value,
};
use crate::memory::{CorrectionRequest, MemoryUpdatePayload, build_correction};
use crate::projection::{TaskPhase, UpstreamReferences};
use crate::readiness::{
    AgentRunOptionsSnapshot, FirstRunReadiness, ModelCatalogSnapshot,
    project_agent_run_options_value, project_first_run_readiness_value,
    project_model_catalog_value,
};
use crate::service::{
    DelegationRecord, DelegationRequest, ServiceError, SessionSnapshot, TaskIntent, TaskIntentHint,
    UpstreamAuthority,
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Notification policy forwarded on personal run submission.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum NotificationMode {
    #[default]
    Default,
    Silent,
}

impl NotificationMode {
    fn as_wire(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Silent => Some("silent"),
        }
    }
}

/// CueMesh `user_task.intent` values for unified task journal coordination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserTaskIntent {
    New,
    Resume,
    Reopen,
    Correct,
}

impl UserTaskIntent {
    fn as_wire(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Resume => "resume",
            Self::Reopen => "reopen",
            Self::Correct => "correct",
        }
    }
}

/// Optional `user_task` hint attached to `POST /api/v1/personal/{agent_id}/runs`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserTaskHint {
    pub intent: UserTaskIntent,
    pub alias: Option<String>,
    pub target_id: Option<String>,
    pub summary: Option<String>,
}

/// Authoritative run receipt returned by CueMesh personal run endpoints.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunReceipt {
    pub run_id: String,
    pub user_task_id: Option<String>,
    pub session_id: Option<String>,
    pub status: Option<String>,
    pub schedule_revision: Option<u64>,
}

/// Structured control receipt returned inside `steer` responses.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ControlReceipt {
    pub action: Option<String>,
    pub status: Option<String>,
    pub run_id: Option<String>,
    pub reason: Option<String>,
}

/// Control receipt returned by `POST /api/v1/personal/{agent_id}/runs/{run_id}/steer`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteerReceipt {
    pub outcome: Option<String>,
    pub cancelled_previous: Option<bool>,
    pub control: Option<ControlReceipt>,
}

/// Schedule definition submitted to `POST /api/v1/personal/{agent_id}/schedules`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleRequest {
    pub id: String,
    pub name: String,
    pub schedule_expr: String,
    pub prompt: String,
    pub enabled: bool,
}

/// Authoritative schedule record returned by CueMesh schedule endpoints.
///
/// `revision` is `None` when an older server omits the field; callers must
/// treat missing revisions as unknown rather than fabricating `1`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleRecord {
    pub id: String,
    pub name: String,
    pub schedule_expr: String,
    pub prompt: String,
    pub enabled: bool,
    pub revision: Option<u64>,
    pub last_run_id: Option<String>,
    pub run_count: Option<u64>,
}

/// A confirmed enabled-state change on one exact schedule revision. The target
/// is preserved verbatim, including an explicit absent target (`None`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleEnableReceipt {
    pub schedule: ScheduleRecord,
    pub target_dcc: Option<String>,
}

/// Receipt returned by `POST /api/v1/personal/{agent_id}/schedules/{sched_id}/run`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleRunReceipt {
    pub run_id: String,
    pub revision: Option<u64>,
    pub run_count: Option<u64>,
}

/// Summary view of `GET /api/v1/inbox`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxSummary {
    pub item_count: usize,
}

/// Registered agent discovered via `GET /api/v1/agents`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredAgent {
    pub id: String,
    pub name: Option<String>,
    pub agent_type: Option<String>,
    pub status: Option<String>,
    pub capabilities: Vec<String>,
}

/// Registered runtime discovered via `GET /api/v1/runtimes`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredRuntime {
    pub id: String,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub agent_ids: Vec<String>,
    pub capabilities: Vec<String>,
}

/// Registered resident bot discovered via `GET /api/v1/bots`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredBot {
    pub id: String,
    pub name: Option<String>,
    pub agent_id: Option<String>,
    pub enabled: bool,
    pub status: Option<String>,
}

/// Eligible registered targets selected dynamically without hardcoded IDs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredTargets {
    pub agents: Vec<RegisteredAgent>,
    pub runtimes: Vec<RegisteredRuntime>,
    pub bots: Vec<RegisteredBot>,
}

/// Request sent to `POST /api/v1/sessions/{session_id}/subagents/assign`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentAssignRequest {
    pub session_id: String,
    pub agent_id: String,
    pub prompt: String,
    pub parent_run_id: String,
    pub idempotency_key: Option<String>,
}

/// Child run lineage returned by subagent assign / children / cancel endpoints.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChildRunRecord {
    pub child_id: String,
    pub run_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub agent_id: Option<String>,
    pub status: Option<String>,
}

impl ChildRunRecord {
    /// Returns true only when upstream explicitly reports a cancelled terminal status.
    pub fn is_confirmed_cancelled(&self) -> bool {
        matches!(self.status.as_deref(), Some("cancelled" | "canceled"))
    }
}

/// Memory update sent to `POST /api/v1/personal/{agent_id}/memory/update`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryUpdateRequest {
    pub action: String,
    pub content: String,
    pub source_event_id: Option<String>,
    pub supersedes: Option<String>,
}

/// Authoritative receipt returned by
/// `POST /api/v1/personal/{agent_id}/memory/update` for an identity-bound
/// correction (`correct`/`retire`/`forget`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryUpdateReceipt {
    pub invalidated: u64,
    pub removed: u64,
    pub source_event_id: Option<String>,
    /// Target memory ID echoed by the authority, when present.
    pub applied_id: Option<String>,
    /// Authoritative revision of the applied mutation, when present.
    pub revision: Option<u64>,
}

/// Identity-, action-, and revision-binding expected from an authoritative
/// memory update receipt before an ID-bound correction can be reported as
/// applied. `expected_revision` is the resulting authoritative revision
/// (`current + 1` from the read-only runtime preflight).
#[derive(Clone, Copy)]
struct MemoryUpdateExpectation<'a> {
    target_id: &'a str,
    action: &'a str,
    expected_revision: u64,
}

/// Configuration for [`CueMeshHttpAuthority`].
#[derive(Clone, Eq, PartialEq)]
pub struct HttpAdapterConfig {
    pub base_url: String,
    pub agent_id: String,
    pub bearer_token: String,
    pub source: String,
    pub notification: NotificationMode,
    pub timeout: Duration,
}

impl fmt::Debug for HttpAdapterConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpAdapterConfig")
            .field("base_url", &self.base_url)
            .field("agent_id", &self.agent_id)
            .field("bearer_token", &"[redacted]")
            .field("source", &self.source)
            .field("notification", &self.notification)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl HttpAdapterConfig {
    pub fn loopback(
        base_url: impl Into<String>,
        agent_id: impl Into<String>,
        bearer_token: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            agent_id: agent_id.into(),
            bearer_token: bearer_token.into(),
            source: "personal-agent".into(),
            notification: NotificationMode::Default,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug)]
struct LocalHint {
    goal_id: String,
    session_id: String,
    user_task_id: Option<String>,
    parent_run_id: Option<String>,
    child_run_id: Option<String>,
    idempotency_key: String,
    scope: String,
    seq: u64,
}

/// Synchronous HTTP adapter implementing [`UpstreamAuthority`] against a
/// loopback CueMesh `v0.19.0` server.
#[derive(Clone)]
pub struct CueMeshHttpAuthority {
    endpoint: LoopbackEndpoint,
    agent_id: String,
    bearer_token: String,
    source: String,
    notification: NotificationMode,
    timeout: Duration,
    hints: BTreeMap<String, LocalHint>,
    next_local_seq: u64,
}

impl fmt::Debug for CueMeshHttpAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CueMeshHttpAuthority")
            .field("endpoint", &self.endpoint)
            .field("agent_id", &self.agent_id)
            .field("bearer_token", &"[redacted]")
            .field("source", &self.source)
            .field("notification", &self.notification)
            .field("timeout", &self.timeout)
            .field("hints", &self.hints)
            .field("next_local_seq", &self.next_local_seq)
            .finish()
    }
}

impl CueMeshHttpAuthority {
    /// Validate configuration fail-closed and construct the adapter.
    ///
    /// Rejects empty fields, disallowed header characters, non-`http://`
    /// schemes, and non-loopback hosts.
    pub fn new(config: HttpAdapterConfig) -> Result<Self, ServiceError> {
        require_non_empty("base_url", &config.base_url)?;
        require_non_empty("agent_id", &config.agent_id)?;
        require_non_empty("bearer_token", &config.bearer_token)?;
        validate_header_value("bearer_token", &config.bearer_token)?;
        require_non_empty("source", &config.source)?;
        let endpoint = LoopbackEndpoint::parse(&config.base_url)?;
        Ok(Self {
            endpoint,
            agent_id: config.agent_id,
            bearer_token: config.bearer_token,
            source: config.source,
            notification: config.notification,
            timeout: config.timeout,
            hints: BTreeMap::new(),
            next_local_seq: 0,
        })
    }

    /// Replace the bearer token (for example, to test revocation or rotation).
    pub fn set_bearer_token(&mut self, token: impl Into<String>) -> Result<(), ServiceError> {
        let token = token.into();
        require_non_empty("bearer_token", &token)?;
        validate_header_value("bearer_token", &token)?;
        self.bearer_token = token;
        Ok(())
    }

    /// Submit a personal run via `POST /api/v1/personal/{agent_id}/runs`.
    pub fn submit_personal_run(
        &self,
        content: &str,
        idempotency_key: &str,
        notification: Option<NotificationMode>,
        user_task: Option<&UserTaskHint>,
    ) -> Result<RunReceipt, ServiceError> {
        require_non_empty("content", content)?;
        require_non_empty("idempotency_key", idempotency_key)?;

        let mut payload = BTreeMap::new();
        payload.insert("content".into(), JsonValue::String(content.into()));
        payload.insert("source".into(), JsonValue::String(self.source.clone()));
        let effective_notification = notification.unwrap_or(self.notification);
        if let Some(mode) = effective_notification.as_wire() {
            payload.insert("notification".into(), JsonValue::String(mode.into()));
        }
        if let Some(hint) = user_task {
            let mut ut = BTreeMap::new();
            ut.insert(
                "intent".into(),
                JsonValue::String(hint.intent.as_wire().into()),
            );
            if let Some(alias) = &hint.alias {
                ut.insert("alias".into(), JsonValue::String(alias.clone()));
            }
            if let Some(target_id) = &hint.target_id {
                ut.insert("target_id".into(), JsonValue::String(target_id.clone()));
            }
            if let Some(summary) = &hint.summary {
                ut.insert("summary".into(), JsonValue::String(summary.clone()));
            }
            payload.insert("user_task".into(), JsonValue::Object(ut));
        }

        let body = JsonValue::Object(payload).to_json_string();
        let path = format!(
            "/api/v1/personal/{}/runs",
            encode_path_segment(&self.agent_id)
        );
        let value = self.request_json("POST", &path, Some(idempotency_key), Some(&body), None)?;
        parse_run_receipt(&value)
    }

    /// Stop an active run via `POST /api/v1/personal/{agent_id}/runs/{run_id}/steer`.
    pub fn steer_stop(
        &self,
        run_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<SteerReceipt, ServiceError> {
        require_non_empty("run_id", run_id)?;
        let mut payload = BTreeMap::new();
        payload.insert("mode".into(), JsonValue::String("stop".into()));
        if let Some(key) = idempotency_key {
            payload.insert("idempotency_key".into(), JsonValue::String(key.into()));
        }
        let body = JsonValue::Object(payload).to_json_string();
        let path = format!(
            "/api/v1/personal/{}/runs/{}/steer",
            encode_path_segment(&self.agent_id),
            encode_path_segment(run_id)
        );
        let value = self.request_json("POST", &path, idempotency_key, Some(&body), Some(run_id))?;
        Ok(SteerReceipt {
            outcome: value.get_str("outcome").map(str::to_string),
            cancelled_previous: value.get("cancelled_previous").and_then(JsonValue::as_bool),
            control: value.get("control").and_then(parse_control_receipt),
        })
    }

    /// Fallback cancellation via `POST /api/v1/runs/{run_id}/cancel`.
    pub fn cancel_run(&self, run_id: &str) -> Result<RunReceipt, ServiceError> {
        require_non_empty("run_id", run_id)?;
        let path = format!("/api/v1/runs/{}/cancel", encode_path_segment(run_id));
        let value = self.request_json("POST", &path, None, Some("{}"), Some(run_id))?;
        parse_run_receipt(&value)
    }

    /// Read run status via `GET /api/v1/runs/{run_id}`.
    pub fn get_run(&self, run_id: &str) -> Result<RunReceipt, ServiceError> {
        require_non_empty("run_id", run_id)?;
        let path = format!("/api/v1/runs/{}", encode_path_segment(run_id));
        let value = self.request_json("GET", &path, None, None, Some(run_id))?;
        parse_run_receipt(&value)
    }

    /// Read user-task status via `GET /api/v1/user-tasks/{user_task_id}`.
    pub fn get_user_task_status(&self, user_task_id: &str) -> Result<Option<String>, ServiceError> {
        require_non_empty("user_task_id", user_task_id)?;
        let path = format!("/api/v1/user-tasks/{}", encode_path_segment(user_task_id));
        let value = self.request_json("GET", &path, None, None, Some(user_task_id))?;
        let status = value
            .get("task")
            .and_then(|task| task.get_str("status"))
            .or_else(|| value.get_str("status"))
            .map(str::to_string);
        Ok(status)
    }

    /// Read session events via `GET /api/v1/sessions/{session_id}/events.json?after={cursor}`.
    ///
    /// Pass `after = None` to start from CueMesh's initial cursor (`-1`) so
    /// sequence `0` is included. Follows `next_after` across pages until the
    /// server returns no further events.
    pub fn get_session_events(
        &self,
        session_id: &str,
        after: Option<u64>,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        let (records, _) = self.fetch_session_events_all(session_id, after)?;
        Ok(records)
    }

    fn fetch_session_events_all(
        &self,
        session_id: &str,
        after: Option<u64>,
    ) -> Result<(Vec<DelegationRecord>, u64), ServiceError> {
        require_non_empty("session_id", session_id)?;
        let mut cursor: i64 = match after {
            Some(seq) => i64::try_from(seq).unwrap_or(i64::MAX),
            None => -1,
        };
        let mut latest_seq: u64 = after.unwrap_or(0);
        let mut records = Vec::new();

        loop {
            let path = format!(
                "/api/v1/sessions/{}/events.json?after={cursor}",
                encode_path_segment(session_id)
            );
            let value = self.request_json_session("GET", &path, session_id)?;
            let items = value
                .get("events")
                .and_then(JsonValue::as_array)
                .or_else(|| value.as_array())
                .unwrap_or(&[]);

            if items.is_empty() {
                break;
            }

            let mut page_max_cursor = cursor;
            for item in items {
                let Some(seq) = item.get("seq").and_then(JsonValue::as_u64) else {
                    continue;
                };
                if let Ok(seq_i64) = i64::try_from(seq)
                    && seq_i64 > page_max_cursor
                {
                    page_max_cursor = seq_i64;
                }
                if seq > latest_seq {
                    latest_seq = seq;
                }
                if let Some(after_seq) = after
                    && seq <= after_seq
                {
                    continue;
                }

                let data = item.get("data");
                // In CueMesh v0.18.0+, top-level `id` identifies the event itself;
                // run/task identity and lifecycle status live inside `data`.
                let Some(task_id) = data
                    .and_then(|d| d.get_str("run_id").or_else(|| d.get_str("task_id")))
                    .or_else(|| item.get_str("run_id").or_else(|| item.get_str("task_id")))
                    .map(str::to_string)
                else {
                    continue;
                };
                let Some(raw_status) = data
                    .and_then(|d| d.get_str("status").or_else(|| d.get_str("phase")))
                    .or_else(|| item.get_str("status").or_else(|| item.get_str("phase")))
                else {
                    continue;
                };

                let hint = self.hints.get(&task_id);
                let phase = status_to_phase(raw_status);
                let user_task_id = data
                    .and_then(|d| d.get_str("user_task_id"))
                    .or_else(|| item.get_str("user_task_id"))
                    .map(str::to_string)
                    .or_else(|| hint.and_then(|h| h.user_task_id.clone()));
                let parent_run_id = data
                    .and_then(|d| d.get_str("parent_run_id"))
                    .or_else(|| item.get_str("parent_run_id"))
                    .map(str::to_string)
                    .or_else(|| hint.and_then(|h| h.parent_run_id.clone()));
                let child_run_id = data
                    .and_then(|d| d.get_str("child_run_id").or_else(|| d.get_str("child_id")))
                    .or_else(|| {
                        item.get_str("child_run_id")
                            .or_else(|| item.get_str("child_id"))
                    })
                    .map(str::to_string)
                    .or_else(|| hint.and_then(|h| h.child_run_id.clone()));
                let receipt = data
                    .and_then(|d| d.get_str("receipt"))
                    .or_else(|| item.get_str("receipt"))
                    .map(str::to_string)
                    .or_else(|| user_task_id.clone());

                records.push(DelegationRecord {
                    refs: UpstreamReferences {
                        goal: data
                            .and_then(|d| d.get_str("goal_id"))
                            .or_else(|| item.get_str("goal_id"))
                            .map(str::to_string)
                            .or_else(|| hint.map(|h| h.goal_id.clone()))
                            .unwrap_or_default(),
                        session: session_id.to_string(),
                        task: Some(task_id),
                        receipt,
                    },
                    user_task_id,
                    parent_run_id,
                    child_run_id,
                    phase,
                    idempotency_key: data
                        .and_then(|d| d.get_str("idempotency_key"))
                        .or_else(|| item.get_str("idempotency_key"))
                        .map(str::to_string)
                        .or_else(|| hint.map(|h| h.idempotency_key.clone()))
                        .unwrap_or_default(),
                    scope: data
                        .and_then(|d| d.get_str("scope"))
                        .or_else(|| item.get_str("scope"))
                        .map(str::to_string)
                        .or_else(|| hint.map(|h| h.scope.clone()))
                        .unwrap_or_default(),
                    seq,
                });
            }

            let next_after = value.get("next_after").and_then(JsonValue::as_i64);
            match next_after {
                Some(next) if next > cursor => {
                    if let Ok(next_u64) = u64::try_from(next)
                        && next_u64 > latest_seq
                    {
                        latest_seq = next_u64;
                    }
                    cursor = next;
                }
                _ if page_max_cursor > cursor => {
                    cursor = page_max_cursor;
                    if value.get("next_after").is_none() {
                        break;
                    }
                }
                _ => break,
            }
        }

        Ok((records, latest_seq))
    }

    /// Read personal timeline entry count via `GET /api/v1/personal/{agent_id}/timeline`.
    pub fn get_timeline_count(&self) -> Result<usize, ServiceError> {
        let path = format!(
            "/api/v1/personal/{}/timeline",
            encode_path_segment(&self.agent_id)
        );
        let value = self.request_json("GET", &path, None, None, None)?;
        let count = value
            .get("messages")
            .and_then(JsonValue::as_array)
            .or_else(|| value.get("items").and_then(JsonValue::as_array))
            .or_else(|| value.get("events").and_then(JsonValue::as_array))
            .or_else(|| value.as_array())
            .map_or(0, |items| items.len());
        Ok(count)
    }

    /// Read inbox item count via `GET /api/v1/inbox`.
    pub fn get_inbox_summary(&self) -> Result<InboxSummary, ServiceError> {
        let value = self.request_json("GET", "/api/v1/inbox", None, None, None)?;
        let item_count = value
            .get("items")
            .and_then(JsonValue::as_array)
            .map_or(0, |items| items.len());
        Ok(InboxSummary { item_count })
    }

    /// Persist a schedule via `POST /api/v1/personal/{agent_id}/schedules`.
    pub fn save_schedule(&self, schedule: &ScheduleRequest) -> Result<bool, ServiceError> {
        require_non_empty("schedule.id", &schedule.id)?;
        require_non_empty("schedule.name", &schedule.name)?;
        require_non_empty("schedule.schedule_expr", &schedule.schedule_expr)?;
        require_non_empty("schedule.prompt", &schedule.prompt)?;

        let mut payload = BTreeMap::new();
        payload.insert("id".into(), JsonValue::String(schedule.id.clone()));
        payload.insert("name".into(), JsonValue::String(schedule.name.clone()));
        payload.insert(
            "schedule_expr".into(),
            JsonValue::String(schedule.schedule_expr.clone()),
        );
        payload.insert("prompt".into(), JsonValue::String(schedule.prompt.clone()));
        payload.insert("enabled".into(), JsonValue::Bool(schedule.enabled));

        let body = JsonValue::Object(payload).to_json_string();
        let path = format!(
            "/api/v1/personal/{}/schedules",
            encode_path_segment(&self.agent_id)
        );
        let value = self.request_json("POST", &path, None, Some(&body), None)?;
        Ok(value
            .get("enabled")
            .and_then(JsonValue::as_bool)
            .unwrap_or(schedule.enabled))
    }

    /// List schedules via `GET /api/v1/personal/{agent_id}/schedules`.
    ///
    /// Preserves missing `revision` fields as `None` so older servers are
    /// never misrepresented as supporting conditional schedule revisions.
    pub fn list_schedules(&self) -> Result<Vec<ScheduleRecord>, ServiceError> {
        let value = self.schedule_list_value()?;
        let items = value
            .get("schedules")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);
        Ok(items.iter().filter_map(parse_schedule_record).collect())
    }

    /// Persist a schedule with optional optimistic-concurrency revision checking.
    ///
    /// When `expected_revision` is `Some(_)`, performs a read-only capability
    /// check (`GET /api/v1/runtime`, falling back to `GET .../schedules` when
    /// the flag is absent) **before** sending any `POST`. Legacy or unknown
    /// authorities (including an empty schedule list without an explicit
    /// `features.schedule_expected_revision: true` flag) fail closed with
    /// [`ServiceError::UnsupportedCapability`] and `applied_id: None` — zero
    /// conditional writes are sent.
    ///
    /// Maps HTTP `409` with numeric `revision` to [`ServiceError::RevisionConflict`].
    /// If a server unexpectedly passes preflight yet returns HTTP `200` without
    /// a numeric `revision` for the saved schedule, returns
    /// [`ServiceError::UnsupportedCapability`] with `applied_id: Some(schedule.id)`.
    /// Because the server returned HTTP `200`, the write **may already have been
    /// applied**; callers must inspect upstream state via [`Self::list_schedules`]
    /// rather than blindly retrying without a revision.
    pub fn save_schedule_checked(
        &self,
        schedule: &ScheduleRequest,
        expected_revision: Option<u64>,
    ) -> Result<ScheduleRecord, ServiceError> {
        let value = self.submit_schedule_request(schedule, expected_revision, None)?;
        let record = find_schedule_record(&value, &schedule.id).ok_or_else(|| {
            if expected_revision.is_some() {
                ServiceError::UnsupportedCapability {
                    capability: "schedule.expected_revision",
                    reason: format!(
                        "server returned HTTP 200 without record `{}` and numeric `revision`; the write may already have been applied — inspect `list_schedules` before retrying",
                        schedule.id
                    ),
                    applied_id: Some(schedule.id.clone()),
                }
            } else {
                ServiceError::Transport {
                    reason: format!(
                        "schedule save response missing record `{}` in `schedules`",
                        schedule.id
                    ),
                }
            }
        })?;
        if expected_revision.is_some() && record.revision.is_none() {
            return Err(ServiceError::UnsupportedCapability {
                capability: "schedule.expected_revision",
                reason: format!(
                    "server returned HTTP 200 without numeric `revision` for schedule `{}`; the write may already have been applied — inspect `list_schedules` before retrying",
                    schedule.id
                ),
                applied_id: Some(schedule.id.clone()),
            });
        }
        Ok(record)
    }

    /// Change only the enabled flag of an existing, revisioned schedule. Reads
    /// its exact configuration, including an explicitly nullable DCC target,
    /// then uses the same conditional save path as other schedule operations.
    /// A validated no-op returns the observed revision without sending a POST.
    /// Missing/mismatched receipts never
    /// indicate success; `applied_id` means inspect before retrying.
    pub fn set_schedule_enabled_checked(
        &self,
        schedule_id: &str,
        expected_revision: u64,
        enabled: bool,
    ) -> Result<ScheduleEnableReceipt, ServiceError> {
        require_non_empty("schedule.id", schedule_id)?;
        let current = find_targeted_schedule(&self.schedule_list_value()?, schedule_id)
            .ok_or_else(|| ServiceError::UnsupportedCapability {
                capability: "schedule.enabled_revision_receipt",
                reason:
                    "authority omitted the requested schedule's complete revisioned configuration"
                        .into(),
                applied_id: None,
            })?;
        let revision = current
            .schedule
            .revision
            .expect("targeted schedule has a revision");
        if revision != expected_revision {
            return Err(ServiceError::RevisionConflict {
                expected: expected_revision,
                current: revision,
                reason: "schedule revision mismatch before enable-state change".into(),
            });
        }
        if current.schedule.enabled == enabled {
            self.ensure_schedule_revision_support(schedule_id)?;
            return Ok(current);
        }
        let next_revision =
            revision
                .checked_add(1)
                .ok_or_else(|| ServiceError::UnsupportedCapability {
                    capability: "schedule.enabled_revision_receipt",
                    reason: "schedule revision cannot advance".into(),
                    applied_id: None,
                })?;
        let request = ScheduleRequest {
            id: current.schedule.id,
            name: current.schedule.name,
            schedule_expr: current.schedule.schedule_expr,
            prompt: current.schedule.prompt,
            enabled,
        };
        let target = current
            .target_dcc
            .clone()
            .map_or(JsonValue::Null, JsonValue::String);
        let value =
            self.submit_schedule_request(&request, Some(expected_revision), Some(target))?;
        let confirmed = find_targeted_schedule(&value, schedule_id).filter(|receipt| {
            value.get("ok").and_then(JsonValue::as_bool) == Some(true)
                && receipt.schedule.name == request.name
                && receipt.schedule.schedule_expr == request.schedule_expr
                && receipt.schedule.prompt == request.prompt
                && receipt.schedule.enabled == enabled
                && receipt.schedule.revision == Some(next_revision)
                && receipt.target_dcc == current.target_dcc
        });
        confirmed.ok_or_else(|| ServiceError::UnsupportedCapability {
            capability: "schedule.enabled_revision_receipt",
            reason: "authority did not confirm the exact enabled state, revision and preserved configuration; inspect list_schedules before retrying".into(),
            applied_id: Some(schedule_id.to_string()),
        })
    }

    fn schedule_list_value(&self) -> Result<JsonValue, ServiceError> {
        let path = format!(
            "/api/v1/personal/{}/schedules",
            encode_path_segment(&self.agent_id)
        );
        self.request_json("GET", &path, None, None, None)
    }

    fn submit_schedule_request(
        &self,
        schedule: &ScheduleRequest,
        expected_revision: Option<u64>,
        target_dcc: Option<JsonValue>,
    ) -> Result<JsonValue, ServiceError> {
        require_non_empty("schedule.id", &schedule.id)?;
        require_non_empty("schedule.name", &schedule.name)?;
        require_non_empty("schedule.schedule_expr", &schedule.schedule_expr)?;
        require_non_empty("schedule.prompt", &schedule.prompt)?;

        if expected_revision.is_some() {
            self.ensure_schedule_revision_support(&schedule.id)?;
        }

        let mut payload = BTreeMap::new();
        payload.insert("id".into(), JsonValue::String(schedule.id.clone()));
        payload.insert("name".into(), JsonValue::String(schedule.name.clone()));
        payload.insert(
            "schedule_expr".into(),
            JsonValue::String(schedule.schedule_expr.clone()),
        );
        payload.insert("prompt".into(), JsonValue::String(schedule.prompt.clone()));
        payload.insert("enabled".into(), JsonValue::Bool(schedule.enabled));
        if let Some(expected) = expected_revision {
            payload.insert("expected_revision".into(), JsonValue::UInt(expected));
        }

        if let Some(target) = target_dcc {
            payload.insert("target_dcc".into(), target);
        }
        let body = JsonValue::Object(payload).to_json_string();
        let path = format!(
            "/api/v1/personal/{}/schedules",
            encode_path_segment(&self.agent_id)
        );
        self.request_schedule_json("POST", &path, Some(&body), None, expected_revision)
    }

    /// Manually trigger a schedule via
    /// `POST /api/v1/personal/{agent_id}/schedules/{sched_id}/run`.
    ///
    /// Preserves disabled-state manual `run-now` semantics. When
    /// `expected_revision` is supplied, performs a read-only capability check
    /// **before** sending any `POST` so legacy or unknown authorities fail
    /// closed with [`ServiceError::UnsupportedCapability`] and `applied_id: None`
    /// (zero runs started). Stale revisions map HTTP `409` to
    /// [`ServiceError::RevisionConflict`]. If a server unexpectedly passes
    /// preflight yet returns HTTP `200` without a numeric `revision`, returns
    /// [`ServiceError::UnsupportedCapability`] with `applied_id: Some(run_id)`.
    /// Because the server returned HTTP `200`, the run **may already have
    /// started**; callers must inspect it via [`Self::get_run`] rather than
    /// retrying blindly.
    pub fn run_schedule_now(
        &self,
        sched_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<ScheduleRunReceipt, ServiceError> {
        require_non_empty("sched_id", sched_id)?;
        if expected_revision.is_some() {
            self.ensure_schedule_revision_support(sched_id)?;
        }
        let body = expected_revision.map(|expected| {
            let mut payload = BTreeMap::new();
            payload.insert("expected_revision".into(), JsonValue::UInt(expected));
            JsonValue::Object(payload).to_json_string()
        });
        let path = format!(
            "/api/v1/personal/{}/schedules/{}/run",
            encode_path_segment(&self.agent_id),
            encode_path_segment(sched_id)
        );
        let value = self.request_schedule_json(
            "POST",
            &path,
            body.as_deref(),
            Some(sched_id),
            expected_revision,
        )?;
        let run_id = value
            .get_str("run_id")
            .or_else(|| value.get_str("id"))
            .ok_or_else(|| ServiceError::Transport {
                reason: "missing `run_id` in schedule run response".into(),
            })?
            .to_string();
        let record = find_schedule_record(&value, sched_id);
        let revision = record.as_ref().and_then(|r| r.revision);
        let run_count = record.as_ref().and_then(|r| r.run_count);
        if expected_revision.is_some() && revision.is_none() {
            return Err(ServiceError::UnsupportedCapability {
                capability: "schedule.expected_revision",
                reason: format!(
                    "server returned HTTP 200 without numeric `revision` for schedule `{sched_id}`; run `{run_id}` may already have started — inspect `get_run` before retrying"
                ),
                applied_id: Some(run_id),
            });
        }
        Ok(ScheduleRunReceipt {
            run_id,
            revision,
            run_count,
        })
    }

    /// Read-only preflight verifying that the upstream authority supports
    /// conditional `expected_revision` schedule operations before any `POST`.
    ///
    /// Never infers capability from a version string alone. Checks
    /// `GET /api/v1/runtime` for an explicit `features.schedule_expected_revision`
    /// boolean first; if the flag is absent (or `/api/v1/runtime` returns `404`),
    /// falls back to `GET /api/v1/personal/{agent_id}/schedules` and requires
    /// observed numeric `revision` values (failing closed on an empty list).
    fn ensure_schedule_revision_support(&self, schedule_id: &str) -> Result<(), ServiceError> {
        match self.request_json("GET", "/api/v1/runtime", None, None, None) {
            Ok(runtime) => {
                match runtime
                    .get("features")
                    .and_then(|features| features.get("schedule_expected_revision"))
                    .and_then(JsonValue::as_bool)
                {
                    Some(true) => return Ok(()),
                    Some(false) => {
                        return Err(ServiceError::UnsupportedCapability {
                            capability: "schedule.expected_revision",
                            reason: "authority runtime explicitly reported `features.schedule_expected_revision = false`; refusing conditional request before mutation".into(),
                            applied_id: None,
                        });
                    }
                    None => {}
                }
            }
            Err(ServiceError::TaskNotFound { .. }) => {}
            Err(err) => return Err(err),
        }

        let schedules = self.list_schedules()?;
        if schedules.is_empty() {
            return Err(ServiceError::UnsupportedCapability {
                capability: "schedule.expected_revision",
                reason: "authority did not advertise `features.schedule_expected_revision` and schedule list is empty; refusing conditional request before mutation".into(),
                applied_id: None,
            });
        }
        if let Some(existing) = schedules.iter().find(|record| record.id == schedule_id) {
            if existing.revision.is_some() {
                return Ok(());
            }
            return Err(ServiceError::UnsupportedCapability {
                capability: "schedule.expected_revision",
                reason: format!(
                    "authority omitted numeric `revision` for schedule `{schedule_id}`; refusing conditional request before mutation"
                ),
                applied_id: None,
            });
        }
        if schedules.iter().all(|record| record.revision.is_some()) {
            return Ok(());
        }
        Err(ServiceError::UnsupportedCapability {
            capability: "schedule.expected_revision",
            reason: "authority omitted numeric `revision` in existing schedule records; refusing conditional request before mutation".into(),
            applied_id: None,
        })
    }

    /// List registered agents via `GET /api/v1/agents`.
    pub fn list_agents(&self) -> Result<Vec<RegisteredAgent>, ServiceError> {
        let value = self.request_json("GET", "/api/v1/agents", None, None, None)?;
        let items = value
            .get("agents")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);
        Ok(items
            .iter()
            .filter_map(|item| {
                let id = item.get_str("id")?.to_string();
                Some(RegisteredAgent {
                    id,
                    name: item.get_str("name").map(str::to_string),
                    agent_type: item
                        .get_str("type")
                        .or_else(|| item.get_str("agent_type"))
                        .map(str::to_string),
                    status: item.get_str("status").map(str::to_string),
                    capabilities: extract_string_list(item.get("capabilities")),
                })
            })
            .collect())
    }

    /// List registered runtimes via `GET /api/v1/runtimes`.
    pub fn list_runtimes(&self) -> Result<Vec<RegisteredRuntime>, ServiceError> {
        let value = self.request_json("GET", "/api/v1/runtimes", None, None, None)?;
        let items = value
            .get("runtimes")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);
        Ok(items
            .iter()
            .filter_map(|item| {
                let id = item.get_str("id")?.to_string();
                Some(RegisteredRuntime {
                    id,
                    kind: item.get_str("kind").map(str::to_string),
                    status: item.get_str("status").map(str::to_string),
                    agent_ids: extract_string_list(item.get("agent_ids")),
                    capabilities: extract_string_list(item.get("capabilities")),
                })
            })
            .collect())
    }

    /// Project first-run runtime and model readiness from the read-only
    /// `GET /api/v1/runtimes` snapshot (`?refresh=true` to request a new probe).
    ///
    /// This method starts no session and mutates no provider or account state.
    /// `refresh = true` only asks the upstream CueMesh service to refresh its
    /// bounded 4-concurrent local discovery probes.
    pub fn first_run_readiness(&self, refresh: bool) -> Result<FirstRunReadiness, ServiceError> {
        let path = if refresh {
            "/api/v1/runtimes?refresh=true"
        } else {
            "/api/v1/runtimes"
        };
        let value = self.request_json("GET", path, None, None, None)?;
        project_first_run_readiness_value(&value)
            .map_err(|reason| ServiceError::Transport { reason })
    }

    /// Fetch the read-only unified model catalog via
    /// `GET /api/v1/models/catalog[?agent={id}][&refresh=true]`.
    ///
    /// Returns `Ok(None)` when talking to an older CueMesh release that returns
    /// HTTP `404` for this endpoint. Auth errors (`401`/`403`), transport
    /// failures, and malformed JSON schemas fail closed.
    pub fn model_catalog(
        &self,
        agent_id: Option<&str>,
        refresh: bool,
    ) -> Result<Option<ModelCatalogSnapshot>, ServiceError> {
        let trimmed_agent = match agent_id {
            Some(raw) => {
                let trimmed = raw.trim();
                require_non_empty("agent_id", trimmed)?;
                validate_header_value("agent_id", trimmed)?;
                Some(trimmed)
            }
            None => None,
        };
        let path = match (trimmed_agent, refresh) {
            (Some(id), true) => format!(
                "/api/v1/models/catalog?agent={}&refresh=true",
                encode_path_segment(id)
            ),
            (Some(id), false) => {
                format!("/api/v1/models/catalog?agent={}", encode_path_segment(id))
            }
            (None, true) => "/api/v1/models/catalog?refresh=true".to_string(),
            (None, false) => "/api/v1/models/catalog".to_string(),
        };
        let Some(value) = self.request_optional_json(&path, trimmed_agent)? else {
            return Ok(None);
        };
        project_model_catalog_value(&value, trimmed_agent)
            .map(Some)
            .map_err(|reason| ServiceError::Transport { reason })
    }

    /// Fetch read-only run-control options for one agent via
    /// `GET /api/v1/agents/{id}/run-options`.
    ///
    /// Returns `Ok(None)` gracefully on HTTP `404` (older CueMesh releases or
    /// unconfigured agents). Auth errors (`401`/`403`), transport failures, and
    /// malformed JSON schemas fail closed.
    pub fn agent_run_options(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentRunOptionsSnapshot>, ServiceError> {
        let trimmed = agent_id.trim();
        require_non_empty("agent_id", trimmed)?;
        validate_header_value("agent_id", trimmed)?;
        let path = format!(
            "/api/v1/agents/{}/run-options",
            encode_path_segment(trimmed)
        );
        let Some(value) = self.request_optional_json(&path, Some(trimmed))? else {
            return Ok(None);
        };
        project_agent_run_options_value(trimmed, &value)
            .map(Some)
            .map_err(|reason| ServiceError::Transport { reason })
    }

    /// List registered bots via `GET /api/v1/bots`.
    pub fn list_bots(&self) -> Result<Vec<RegisteredBot>, ServiceError> {
        let value = self.request_json("GET", "/api/v1/bots", None, None, None)?;
        let items = value
            .get("bots")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);
        Ok(items
            .iter()
            .filter_map(|item| {
                let id = item.get_str("id")?.to_string();
                Some(RegisteredBot {
                    id,
                    name: item.get_str("name").map(str::to_string),
                    agent_id: item.get_str("agent_id").map(str::to_string),
                    enabled: item
                        .get("enabled")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(true),
                    status: item.get_str("status").map(str::to_string),
                })
            })
            .collect())
    }

    /// Dynamically discover eligible registered bots, agents, and runtimes
    /// without hardcoding any bot or agent identifier.
    pub fn discover_eligible_targets(
        &self,
        required_capability: Option<&str>,
    ) -> Result<DiscoveredTargets, ServiceError> {
        let agents: Vec<RegisteredAgent> = self
            .list_agents()?
            .into_iter()
            .filter(|a| {
                is_active_status(a.status.as_deref())
                    && has_capability(&a.capabilities, required_capability)
            })
            .collect();
        let runtimes: Vec<RegisteredRuntime> = self
            .list_runtimes()?
            .into_iter()
            .filter(|r| {
                is_active_status(r.status.as_deref())
                    && has_capability(&r.capabilities, required_capability)
            })
            .collect();
        let bots: Vec<RegisteredBot> = self
            .list_bots()?
            .into_iter()
            .filter(|b| {
                b.enabled
                    && is_active_status(b.status.as_deref())
                    && (required_capability.is_none()
                        || b.agent_id
                            .as_deref()
                            .is_some_and(|aid| agents.iter().any(|a| a.id == aid)))
            })
            .collect();
        Ok(DiscoveredTargets {
            agents,
            runtimes,
            bots,
        })
    }

    /// Delegate a child run under `parent_run_id` via
    /// `POST /api/v1/sessions/{session_id}/subagents/assign` using the
    /// CueMesh `v0.18.0+` `AssignSubagentInput` contract.
    pub fn assign_subagent(
        &self,
        req: &SubagentAssignRequest,
    ) -> Result<ChildRunRecord, ServiceError> {
        require_non_empty("session_id", &req.session_id)?;
        require_non_empty("agent_id", &req.agent_id)?;
        require_non_empty("prompt", &req.prompt)?;
        require_non_empty("parent_run_id", &req.parent_run_id)?;
        let key = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .ok_or(ServiceError::EmptyField("idempotency_key"))?;

        let mut recipient = BTreeMap::new();
        recipient.insert("agent_id".into(), JsonValue::String(req.agent_id.clone()));
        recipient.insert("label".into(), JsonValue::String(req.agent_id.clone()));
        recipient.insert("task".into(), JsonValue::String(req.prompt.clone()));
        recipient.insert("instructions".into(), JsonValue::String(String::new()));
        recipient.insert("skill_ids".into(), JsonValue::Array(Vec::new()));

        let mut payload = BTreeMap::new();
        payload.insert("key".into(), JsonValue::String(key.to_string()));
        payload.insert("recipient".into(), JsonValue::Object(recipient));
        payload.insert(
            "parent_run_id".into(),
            JsonValue::String(req.parent_run_id.clone()),
        );
        let body = JsonValue::Object(payload).to_json_string();
        let path = format!(
            "/api/v1/sessions/{}/subagents/assign",
            encode_path_segment(&req.session_id)
        );
        let value = self.request_json(
            "POST",
            &path,
            Some(key),
            Some(&body),
            Some(&req.parent_run_id),
        )?;
        let children = value
            .get("children")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| ServiceError::Transport {
                reason: "subagent assign response missing `children` array".into(),
            })?;
        let selected = select_assigned_child(children, &req.agent_id, &req.agent_id)?;
        parse_child_run(selected, Some(&req.parent_run_id))
    }

    /// List child runs associated with `parent_run_id` via
    /// `GET /api/v1/runs/{parent_run_id}/children`.
    pub fn list_run_children(
        &self,
        parent_run_id: &str,
    ) -> Result<Vec<ChildRunRecord>, ServiceError> {
        require_non_empty("parent_run_id", parent_run_id)?;
        let path = format!(
            "/api/v1/runs/{}/children",
            encode_path_segment(parent_run_id)
        );
        let value = self.request_json("GET", &path, None, None, Some(parent_run_id))?;
        let items = value
            .get("children")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);
        Ok(items
            .iter()
            .filter_map(|item| parse_child_run(item, Some(parent_run_id)).ok())
            .collect())
    }

    /// Cancel only a single child subagent run via
    /// `POST /api/v1/sessions/{session_id}/subagents/{child_id}/cancel`.
    ///
    /// Does not fabricate a cancelled status; inspect
    /// [`ChildRunRecord::is_confirmed_cancelled`] to confirm upstream outcome.
    pub fn cancel_subagent(
        &self,
        session_id: &str,
        child_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<ChildRunRecord, ServiceError> {
        require_non_empty("session_id", session_id)?;
        require_non_empty("child_id", child_id)?;
        let path = format!(
            "/api/v1/sessions/{}/subagents/{}/cancel",
            encode_path_segment(session_id),
            encode_path_segment(child_id)
        );
        let value =
            self.request_json("POST", &path, idempotency_key, Some("{}"), Some(child_id))?;
        let mut child = parse_child_run(&value, None).unwrap_or(ChildRunRecord {
            child_id: child_id.to_string(),
            run_id: value.get_str("run_id").map(str::to_string),
            parent_run_id: value.get_str("parent_run_id").map(str::to_string),
            agent_id: value.get_str("agent_id").map(str::to_string),
            status: value.get_str("status").map(str::to_string),
        });
        if child.child_id.is_empty() {
            child.child_id = child_id.to_string();
        }
        Ok(child)
    }

    /// Update personal memory provenance via
    /// `POST /api/v1/personal/{agent_id}/memory/update`.
    pub fn update_memory(
        &self,
        req: &MemoryUpdateRequest,
    ) -> Result<MemoryUpdateReceipt, ServiceError> {
        require_non_empty("memory.action", &req.action)?;
        require_non_empty("memory.content", &req.content)?;

        let mut payload = BTreeMap::new();
        payload.insert("action".into(), JsonValue::String(req.action.clone()));
        payload.insert("content".into(), JsonValue::String(req.content.clone()));
        if let Some(source_event_id) = &req.source_event_id {
            payload.insert(
                "source_event_id".into(),
                JsonValue::String(source_event_id.clone()),
            );
        }
        if let Some(supersedes) = &req.supersedes {
            payload.insert("supersedes".into(), JsonValue::String(supersedes.clone()));
        }
        let body = JsonValue::Object(payload).to_json_string();
        self.post_memory_update(&body, None)
    }

    /// Validate and forward an explicit user correction, retirement, or forget
    /// request to `POST /api/v1/personal/{agent_id}/memory/update`.
    ///
    /// Boundary validation rejects malformed scope, empty content on a
    /// correction, new content on retire/forget, and raw secret material before
    /// any HTTP request is sent. A read-only runtime preflight then requires
    /// `features.memory_id_bound_mutations = true`, and the authoritative
    /// receipt must prove the requested target ID, action, and numeric revision
    /// before reporting success, so released CueMesh `v0.19.0` never reports a
    /// silent no-op as an applied correction.
    /// Sharing is carried verbatim and never widened.
    pub fn correct_memory(
        &self,
        request: &CorrectionRequest,
    ) -> Result<MemoryUpdateReceipt, ServiceError> {
        let payload = build_correction(request).map_err(|err| ServiceError::Conflict {
            reason: err.to_string(),
        })?;
        if payload.agent_id.trim() != self.agent_id.trim() {
            return Err(ServiceError::Conflict {
                reason: "memory correction agent scope does not match adapter agent_id".into(),
            });
        }
        let expected_revision =
            self.ensure_memory_correction_support(&payload.action, &payload.supersedes)?;
        let body = memory_payload_to_json(&payload);
        self.post_memory_update(
            &body,
            Some(MemoryUpdateExpectation {
                target_id: &payload.supersedes,
                action: &payload.action,
                expected_revision,
            }),
        )
    }

    /// Read-only preflight verifying that the upstream authority supports
    /// identity- and revision-bound memory corrections before any mutation,
    /// returning the expected post-mutation authoritative revision.
    ///
    /// Released CueMesh `v0.19.0` accepts only `remember`, `forget`, and `topic`
    /// actions and routes `forget` to keyword deletion (`content`), so a
    /// `correct`/`retire`/`forget` payload carrying `supersedes` would either be
    /// rejected or silently applied as a no-op. Never translates a record ID to
    /// a keyword, never infers capability from HTTP `2xx`, and requires an
    /// explicit runtime feature flag plus a numeric `memory_revision` from which
    /// the resulting `revision` in the authoritative receipt can be proven.
    fn ensure_memory_correction_support(
        &self,
        action: &str,
        target_id: &str,
    ) -> Result<u64, ServiceError> {
        let runtime = self.request_json("GET", "/api/v1/runtime", None, None, None)?;
        let supported = runtime
            .get("features")
            .and_then(|features| features.get("memory_id_bound_mutations"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if !supported {
            return Err(ServiceError::UnsupportedCapability {
                capability: "memory.id_bound_mutations",
                reason: format!(
                    "authority runtime did not advertise `features.memory_id_bound_mutations = true`; refusing `{action}` for memory `{target_id}` before mutation"
                ),
                applied_id: None,
            });
        }
        let current_revision = runtime.get("memory_revision").and_then(JsonValue::as_u64);
        let Some(current) = current_revision else {
            return Err(ServiceError::UnsupportedCapability {
                capability: "memory.id_bound_mutations",
                reason: format!(
                    "authority runtime omitted a numeric `memory_revision`; refusing `{action}` for memory `{target_id}` before mutation"
                ),
                applied_id: None,
            });
        };
        current.checked_add(1).ok_or_else(|| ServiceError::UnsupportedCapability {
            capability: "memory.id_bound_mutations",
            reason: format!(
                "authority runtime `memory_revision` overflows; refusing `{action}` for memory `{target_id}` before mutation"
            ),
            applied_id: None,
        })
    }

    fn post_memory_update(
        &self,
        body: &str,
        expected: Option<MemoryUpdateExpectation<'_>>,
    ) -> Result<MemoryUpdateReceipt, ServiceError> {
        let path = format!(
            "/api/v1/personal/{}/memory/update",
            encode_path_segment(&self.agent_id)
        );
        let value = self.request_json("POST", &path, None, Some(body), None)?;
        let invalidated = value
            .get("invalidated")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        let removed = value
            .get("removed")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        if let Some(expected) = expected {
            let applied_id = value.get_str("applied_id").map(str::to_string);
            let revision = value.get("revision").and_then(JsonValue::as_u64);
            if invalidated == 0 && removed == 0 {
                return Err(ServiceError::UnsupportedCapability {
                    capability: "memory.id_bound_mutations",
                    reason: format!(
                        "authority returned HTTP 200 with zero `invalidated` and `removed` counts; refusing to report `{action}` for memory `{target_id}` as applied (unknown / not applied — no proof of mutation)",
                        action = expected.action,
                        target_id = expected.target_id
                    ),
                    // Zero / no-op response contains no proof of application.
                    applied_id: None,
                });
            }
            let mismatch = if applied_id.as_deref() != Some(expected.target_id) {
                Some("did not echo the requested target `applied_id`")
            } else if value.get_str("action") != Some(expected.action) {
                Some("did not echo the requested `action`")
            } else if revision != Some(expected.expected_revision) {
                Some("did not echo the expected authoritative `revision`")
            } else {
                None
            };
            if let Some(reason) = mismatch {
                return Err(ServiceError::UnsupportedCapability {
                    capability: "memory.id_bound_mutations",
                    reason: format!(
                        "authority {reason}; refusing to report `{action}` for memory `{target_id}` as applied (the mutation may already have occurred — inspect upstream state)",
                        action = expected.action,
                        target_id = expected.target_id
                    ),
                    applied_id,
                });
            }
            return Ok(MemoryUpdateReceipt {
                invalidated,
                removed,
                source_event_id: value.get_str("source_event_id").map(str::to_string),
                applied_id,
                revision,
            });
        }
        Ok(MemoryUpdateReceipt {
            invalidated,
            removed,
            source_event_id: value.get_str("source_event_id").map(str::to_string),
            applied_id: None,
            revision: value.get("revision").and_then(JsonValue::as_u64),
        })
    }

    fn request_json(
        &self,
        method: &str,
        path_and_query: &str,
        idempotency_key: Option<&str>,
        json_body: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<JsonValue, ServiceError> {
        let resp = send_request(
            &self.endpoint,
            method,
            path_and_query,
            &self.bearer_token,
            idempotency_key,
            json_body,
            self.timeout,
        )?;
        decode_response(resp.status, &resp.body, task_id, None)
    }

    fn request_optional_json(
        &self,
        path_and_query: &str,
        resource_id: Option<&str>,
    ) -> Result<Option<JsonValue>, ServiceError> {
        let resp = send_request(
            &self.endpoint,
            "GET",
            path_and_query,
            &self.bearer_token,
            None,
            None,
            self.timeout,
        )?;
        if resp.status == 404 {
            return Ok(None);
        }
        decode_response(resp.status, &resp.body, resource_id, None).map(Some)
    }

    fn request_schedule_json(
        &self,
        method: &str,
        path_and_query: &str,
        json_body: Option<&str>,
        task_id: Option<&str>,
        expected_revision: Option<u64>,
    ) -> Result<JsonValue, ServiceError> {
        let resp = send_request(
            &self.endpoint,
            method,
            path_and_query,
            &self.bearer_token,
            None,
            json_body,
            self.timeout,
        )?;
        if resp.status == 409
            && let Some(expected) = expected_revision
            && let Ok(text) = std::str::from_utf8(&resp.body)
            && let Ok(parsed) = parse_json(text)
            && let Some(current) = parsed.get("revision").and_then(JsonValue::as_u64)
        {
            return Err(ServiceError::RevisionConflict {
                expected,
                current,
                reason: extract_message(&parsed)
                    .unwrap_or_else(|| "schedule revision mismatch".into()),
            });
        }
        decode_response(resp.status, &resp.body, task_id, None)
    }

    fn request_json_session(
        &self,
        method: &str,
        path_and_query: &str,
        session_id: &str,
    ) -> Result<JsonValue, ServiceError> {
        let resp = send_request(
            &self.endpoint,
            method,
            path_and_query,
            &self.bearer_token,
            None,
            None,
            self.timeout,
        )?;
        decode_response(resp.status, &resp.body, None, Some(session_id))
    }

    fn record_from_hint(
        &mut self,
        run_id: String,
        phase: TaskPhase,
        receipt: Option<String>,
    ) -> DelegationRecord {
        self.next_local_seq += 1;
        let seq = self.next_local_seq;
        let hint = self.hints.get(&run_id).cloned();
        if let Some(existing) = self.hints.get_mut(&run_id) {
            existing.seq = seq;
            if receipt.is_some() {
                existing.user_task_id.clone_from(&receipt);
            }
        }
        let resolved_user_task_id = receipt
            .clone()
            .or_else(|| hint.as_ref().and_then(|h| h.user_task_id.clone()));
        DelegationRecord {
            refs: UpstreamReferences {
                goal: hint.as_ref().map(|h| h.goal_id.clone()).unwrap_or_default(),
                session: hint
                    .as_ref()
                    .map(|h| h.session_id.clone())
                    .unwrap_or_default(),
                task: Some(run_id),
                receipt: resolved_user_task_id.clone(),
            },
            user_task_id: resolved_user_task_id,
            parent_run_id: hint.as_ref().and_then(|h| h.parent_run_id.clone()),
            child_run_id: hint.as_ref().and_then(|h| h.child_run_id.clone()),
            phase,
            idempotency_key: hint
                .as_ref()
                .map(|h| h.idempotency_key.clone())
                .unwrap_or_default(),
            scope: hint.as_ref().map(|h| h.scope.clone()).unwrap_or_default(),
            seq,
        }
    }
}

impl UpstreamAuthority for CueMeshHttpAuthority {
    fn submit_delegation(
        &mut self,
        request: &DelegationRequest,
    ) -> Result<DelegationRecord, ServiceError> {
        if request
            .parent_run_id
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
        {
            return Err(ServiceError::Conflict {
                reason:
                    "parent_run_id is not supported by submit_personal_run; use assign_subagent"
                        .into(),
            });
        }
        if let Some(target_agent_id) = request
            .target_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            && target_agent_id != self.agent_id
        {
            return Err(ServiceError::Conflict {
                reason: format!(
                    "target_agent_id `{target_agent_id}` does not match configured personal agent `{}`; use assign_subagent or configure a matching authority",
                    self.agent_id
                ),
            });
        }
        let base_content = request
            .content
            .as_deref()
            .filter(|c| !c.trim().is_empty())
            .ok_or(ServiceError::EmptyField("content"))?;
        let content = match request
            .context
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            Some(ctx) => format!("{base_content}\n\nContext: {ctx}"),
            None => base_content.to_string(),
        };
        let hint = request.user_task.as_ref().map(task_intent_hint_to_wire);
        let receipt = self.submit_personal_run(
            &content,
            &request.idempotency_key,
            Some(self.notification),
            hint.as_ref(),
        )?;
        let phase = receipt
            .status
            .as_deref()
            .map(status_to_phase)
            .unwrap_or(TaskPhase::Delegated);
        let upstream_receipt = receipt.user_task_id.clone();

        self.hints.insert(
            receipt.run_id.clone(),
            LocalHint {
                goal_id: request.goal_id.clone(),
                session_id: receipt
                    .session_id
                    .clone()
                    .unwrap_or_else(|| request.session_id.clone()),
                user_task_id: upstream_receipt.clone(),
                parent_run_id: None,
                child_run_id: None,
                idempotency_key: request.idempotency_key.clone(),
                scope: request.scope.clone(),
                seq: 0,
            },
        );
        Ok(self.record_from_hint(receipt.run_id, phase, upstream_receipt))
    }

    fn verify_result(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        let run = self.get_run(task_id)?;
        let phase = run
            .status
            .as_deref()
            .map(status_to_phase)
            .unwrap_or(TaskPhase::Delegated);
        Ok(self.record_from_hint(run.run_id, phase, run.user_task_id))
    }

    fn cancel_task(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        let (phase, receipt) = match self.steer_stop(task_id, None) {
            Ok(steer) => {
                if steer.outcome.as_deref() == Some("refused") {
                    let reason = steer
                        .control
                        .as_ref()
                        .and_then(|c| c.reason.as_deref())
                        .unwrap_or("steer stop refused");
                    return Err(ServiceError::Conflict {
                        reason: format!("cannot cancel `{task_id}`: {reason}"),
                    });
                }
                let control_status = steer.control.as_ref().and_then(|c| c.status.as_deref());
                let is_terminal = matches!(control_status, Some("cancelled" | "canceled"))
                    || (steer.outcome.as_deref() == Some("stopped")
                        && steer.cancelled_previous == Some(true)
                        && !matches!(control_status, Some("cancel_requested" | "pending")));
                if is_terminal {
                    (TaskPhase::Cancelled, None)
                } else if matches!(control_status, Some("cancel_requested" | "pending")) {
                    (TaskPhase::Delegated, None)
                } else {
                    let run = self.get_run(task_id)?;
                    let phase = run
                        .status
                        .as_deref()
                        .map(status_to_phase)
                        .unwrap_or(TaskPhase::Delegated);
                    (phase, run.user_task_id)
                }
            }
            Err(ServiceError::TaskNotFound { .. }) => {
                let cancelled = self.cancel_run(task_id)?;
                let phase = cancelled
                    .status
                    .as_deref()
                    .map(status_to_phase)
                    .unwrap_or(TaskPhase::Delegated);
                (phase, cancelled.user_task_id)
            }
            Err(err) => return Err(err),
        };
        Ok(self.record_from_hint(task_id.to_string(), phase, receipt))
    }

    fn snapshot_session(&self, session_id: &str) -> Result<SessionSnapshot, ServiceError> {
        let (records, latest_seq) = self.fetch_session_events_all(session_id, None)?;
        Ok(SessionSnapshot {
            session_id: session_id.to_string(),
            records,
            latest_seq,
        })
    }

    fn events_since(
        &self,
        session_id: &str,
        after_seq: u64,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        self.get_session_events(session_id, Some(after_seq))
    }

    fn events_since_cursor(
        &self,
        session_id: &str,
        after_seq: Option<u64>,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        self.get_session_events(session_id, after_seq)
    }
}

fn decode_response(
    status: u16,
    body: &[u8],
    task_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<JsonValue, ServiceError> {
    if !(200..=299).contains(&status) {
        let msg = extract_error_message(body);
        return match status {
            401 => Err(ServiceError::Unauthorized {
                reason: msg.unwrap_or_else(|| "unauthorized".into()),
            }),
            403 => Err(ServiceError::PermissionDenied {
                scope: "personal".into(),
                reason: msg.unwrap_or_else(|| "forbidden".into()),
            }),
            404 => {
                if let Some(id) = session_id {
                    Err(ServiceError::SessionNotFound {
                        session_id: id.to_string(),
                    })
                } else {
                    Err(ServiceError::TaskNotFound {
                        task_id: task_id.unwrap_or("unknown").to_string(),
                    })
                }
            }
            409 => Err(ServiceError::Conflict {
                reason: msg.unwrap_or_else(|| "conflict".into()),
            }),
            code => Err(ServiceError::Transport {
                reason: format!("unexpected HTTP status {code}: {}", msg.unwrap_or_default()),
            }),
        };
    }

    let text = std::str::from_utf8(body).map_err(|_| ServiceError::Transport {
        reason: "response body is not valid UTF-8".into(),
    })?;
    if text.trim().is_empty() {
        Ok(JsonValue::Null)
    } else {
        parse_json(text).map_err(|err| ServiceError::Transport {
            reason: format!("invalid JSON response: {err}"),
        })
    }
}

fn extract_error_message(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(parsed) = parse_json(text)
        && let Some(msg) = extract_message(&parsed)
    {
        return Some(msg);
    }
    Some(text.to_string())
}

fn parse_control_receipt(value: &JsonValue) -> Option<ControlReceipt> {
    if !matches!(value, JsonValue::Object(_)) {
        return None;
    }
    Some(ControlReceipt {
        action: value
            .get_str("action")
            .or_else(|| value.get_str("mode"))
            .or_else(|| value.get_str("kind"))
            .map(str::to_string),
        status: value
            .get_str("status")
            .or_else(|| value.get_str("state"))
            .map(str::to_string),
        run_id: value.get_str("run_id").map(str::to_string),
        reason: value
            .get_str("reason")
            .or_else(|| value.get_str("detail"))
            .or_else(|| value.get_str("message"))
            .map(str::to_string),
    })
}

fn extract_message(value: &JsonValue) -> Option<String> {
    value
        .get_str("error")
        .or_else(|| value.get_str("message"))
        .or_else(|| value.get_str("detail"))
        .map(str::to_string)
}

fn parse_run_receipt(value: &JsonValue) -> Result<RunReceipt, ServiceError> {
    let run_id = value
        .get_str("id")
        .or_else(|| value.get_str("run_id"))
        .ok_or_else(|| ServiceError::Transport {
            reason: "missing `id` or `run_id` in run response".into(),
        })?
        .to_string();
    let schedule_revision = value
        .get("context")
        .and_then(|ctx| ctx.get("attrs"))
        .and_then(|attrs| attrs.get("schedule_revision"))
        .and_then(JsonValue::as_u64);
    Ok(RunReceipt {
        run_id,
        user_task_id: value.get_str("user_task_id").map(str::to_string),
        session_id: value.get_str("session_id").map(str::to_string),
        status: value.get_str("status").map(str::to_string),
        schedule_revision,
    })
}

fn parse_schedule_record(value: &JsonValue) -> Option<ScheduleRecord> {
    let id = value.get_str("id")?.to_string();
    Some(ScheduleRecord {
        id,
        name: value.get_str("name").unwrap_or_default().to_string(),
        schedule_expr: value
            .get_str("schedule_expr")
            .or_else(|| value.get_str("cron"))
            .unwrap_or_default()
            .to_string(),
        prompt: value.get_str("prompt").unwrap_or_default().to_string(),
        enabled: value
            .get("enabled")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        revision: value.get("revision").and_then(JsonValue::as_u64),
        last_run_id: value.get_str("last_run_id").map(str::to_string),
        run_count: value.get("run_count").and_then(JsonValue::as_u64),
    })
}

fn find_schedule_record(value: &JsonValue, sched_id: &str) -> Option<ScheduleRecord> {
    let items = value.get("schedules").and_then(JsonValue::as_array)?;
    items
        .iter()
        .filter_map(parse_schedule_record)
        .find(|record| record.id == sched_id)
}

fn find_targeted_schedule(value: &JsonValue, id: &str) -> Option<ScheduleEnableReceipt> {
    let items = value.get("schedules").and_then(JsonValue::as_array)?;
    let item = items.iter().find(|item| item.get_str("id") == Some(id))?;
    // Unlike the older display projection, a conditional edit requires exact
    // fields from the wire, never missing-field defaults.
    item.get_str("name")?;
    item.get_str("schedule_expr")
        .or_else(|| item.get_str("cron"))?;
    item.get_str("prompt")?;
    item.get("enabled")?.as_bool()?;
    let target_dcc = match item.get("target_dcc")? {
        JsonValue::Null => None,
        JsonValue::String(value) => Some(value.clone()),
        _ => return None,
    };
    let schedule = parse_schedule_record(item)?;
    schedule.revision.filter(|revision| *revision > 0)?;
    Some(ScheduleEnableReceipt {
        schedule,
        target_dcc,
    })
}

fn status_to_phase(status: &str) -> TaskPhase {
    match status {
        "completed" | "verified" => TaskPhase::Verified,
        "cancelled" | "canceled" => TaskPhase::Cancelled,
        "failed" | "denied" => TaskPhase::Denied,
        "idle" => TaskPhase::Idle,
        "proposed" => TaskPhase::Proposed,
        _ => TaskPhase::Delegated,
    }
}

fn task_intent_hint_to_wire(hint: &TaskIntentHint) -> UserTaskHint {
    let intent = match hint.intent {
        TaskIntent::New => UserTaskIntent::New,
        TaskIntent::Resume => UserTaskIntent::Resume,
        TaskIntent::Reopen => UserTaskIntent::Reopen,
        TaskIntent::Correct => UserTaskIntent::Correct,
    };
    UserTaskHint {
        intent,
        alias: hint.alias.clone(),
        target_id: hint.target_id.clone(),
        summary: hint.summary.clone(),
    }
}

fn memory_payload_to_json(payload: &MemoryUpdatePayload) -> String {
    let mut map = BTreeMap::new();
    map.insert("action".into(), JsonValue::String(payload.action.clone()));
    map.insert("content".into(), JsonValue::String(payload.content.clone()));
    map.insert(
        "source_event_id".into(),
        JsonValue::String(payload.source_event_id.clone()),
    );
    map.insert(
        "captured_at".into(),
        JsonValue::String(payload.captured_at.clone()),
    );
    map.insert(
        "supersedes".into(),
        JsonValue::String(payload.supersedes.clone()),
    );
    map.insert(
        "memory_class".into(),
        JsonValue::String(payload.memory_class.clone()),
    );
    map.insert("sharing".into(), JsonValue::String(payload.sharing.clone()));
    map.insert(
        "account_id".into(),
        JsonValue::String(payload.account_id.clone()),
    );
    map.insert(
        "project_id".into(),
        JsonValue::String(payload.project_id.clone()),
    );
    map.insert(
        "agent_id".into(),
        JsonValue::String(payload.agent_id.clone()),
    );
    map.insert(
        "source_ref".into(),
        JsonValue::String(payload.source_ref.clone()),
    );
    JsonValue::Object(map).to_json_string()
}

fn extract_string_list(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn is_active_status(status: Option<&str>) -> bool {
    !matches!(
        status,
        Some("offline" | "disabled" | "stopped" | "unavailable" | "error")
    )
}

fn has_capability(caps: &[String], required: Option<&str>) -> bool {
    match required {
        None => true,
        Some(cap) => caps.iter().any(|c| c == cap),
    }
}

fn select_assigned_child<'a>(
    children: &'a [JsonValue],
    agent_id: &str,
    label: &str,
) -> Result<&'a JsonValue, ServiceError> {
    if children.is_empty() {
        return Err(ServiceError::Transport {
            reason: "subagent assign response returned empty `children` array".into(),
        });
    }
    let by_agent: Vec<&JsonValue> = children
        .iter()
        .filter(|item| item.get_str("agent_id") == Some(agent_id))
        .collect();
    if by_agent.len() == 1 {
        return Ok(by_agent[0]);
    }
    if by_agent.len() > 1 {
        let by_label: Vec<&JsonValue> = by_agent
            .into_iter()
            .filter(|item| item.get_str("label") == Some(label))
            .collect();
        if by_label.len() == 1 {
            return Ok(by_label[0]);
        }
        return Err(ServiceError::Transport {
            reason: format!(
                "ambiguous subagent assign response: multiple children matched agent `{agent_id}`"
            ),
        });
    }
    Err(ServiceError::Transport {
        reason: format!("subagent assign response did not contain child for agent `{agent_id}`"),
    })
}

fn parse_child_run(
    value: &JsonValue,
    default_parent: Option<&str>,
) -> Result<ChildRunRecord, ServiceError> {
    let child_id = value
        .get_str("child_id")
        .or_else(|| value.get_str("child_run_id"))
        .or_else(|| value.get_str("session_id"))
        .or_else(|| value.get_str("id"))
        .or_else(|| value.get_str("run_id"))
        .ok_or_else(|| ServiceError::Transport {
            reason: "missing child identifier in subagent response".into(),
        })?
        .to_string();
    Ok(ChildRunRecord {
        child_id,
        run_id: value
            .get_str("child_run_id")
            .or_else(|| value.get_str("run_id"))
            .map(str::to_string),
        parent_run_id: value
            .get_str("parent_run_id")
            .map(str::to_string)
            .or_else(|| default_parent.map(str::to_string)),
        agent_id: value.get_str("agent_id").map(str::to_string),
        status: value.get_str("status").map(str::to_string),
    })
}

fn require_non_empty(field: &'static str, value: &str) -> Result<(), ServiceError> {
    if value.trim().is_empty() {
        Err(ServiceError::EmptyField(field))
    } else {
        Ok(())
    }
}
