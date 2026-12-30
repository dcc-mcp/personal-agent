//! Opt-in synchronous HTTP/1.1 authority adapter for CueMesh `v0.18.0`.
//!
//! Targets the isolated loopback personal/user-task endpoints defined by
//! `docs/personal-service-contract.md` in CueMesh `v0.18.0`.
//!
//! This adapter never mints task/receipt identities, never stores credentials
//! beyond the caller-supplied bearer token, and rejects non-loopback URLs.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::http_wire::{
    JsonValue, LoopbackEndpoint, encode_path_segment, parse_json, send_request,
};
use crate::projection::{TaskPhase, UpstreamReferences};
use crate::service::{
    DelegationRecord, DelegationRequest, ServiceError, SessionSnapshot, UpstreamAuthority,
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
}

/// Control receipt returned by `POST /api/v1/personal/{agent_id}/runs/{run_id}/steer`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteerReceipt {
    pub outcome: Option<String>,
    pub cancelled_previous: Option<bool>,
    pub control: Option<String>,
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

/// Summary view of `GET /api/v1/inbox`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxSummary {
    pub item_count: usize,
}

/// Configuration for [`CueMeshHttpAuthority`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpAdapterConfig {
    pub base_url: String,
    pub agent_id: String,
    pub bearer_token: String,
    pub source: String,
    pub notification: NotificationMode,
    pub timeout: Duration,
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
    idempotency_key: String,
    scope: String,
    seq: u64,
}

/// Synchronous HTTP adapter implementing [`UpstreamAuthority`] against a
/// loopback CueMesh `v0.18.0` server.
#[derive(Clone, Debug)]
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

impl CueMeshHttpAuthority {
    /// Validate configuration fail-closed and construct the adapter.
    ///
    /// Rejects empty fields, non-`http://` schemes, and non-loopback hosts.
    pub fn new(config: HttpAdapterConfig) -> Result<Self, ServiceError> {
        require_non_empty("base_url", &config.base_url)?;
        require_non_empty("agent_id", &config.agent_id)?;
        require_non_empty("bearer_token", &config.bearer_token)?;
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
    pub fn set_bearer_token(&mut self, token: impl Into<String>) {
        self.bearer_token = token.into();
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
            control: value.get_str("control").map(str::to_string),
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

    /// Read session events via `GET /api/v1/sessions/{session_id}/events.json?after={after}`.
    pub fn get_session_events(
        &self,
        session_id: &str,
        after: u64,
    ) -> Result<Vec<DelegationRecord>, ServiceError> {
        require_non_empty("session_id", session_id)?;
        let path = format!(
            "/api/v1/sessions/{}/events.json?after={after}",
            encode_path_segment(session_id)
        );
        let value = self.request_json_session("GET", &path, session_id)?;
        let items = value
            .get("events")
            .and_then(JsonValue::as_array)
            .or_else(|| value.as_array())
            .unwrap_or(&[]);

        let mut records = Vec::new();
        for item in items {
            let seq = item.get("seq").and_then(JsonValue::as_u64).unwrap_or(0);
            if seq <= after {
                continue;
            }
            let task_id = item
                .get_str("run_id")
                .or_else(|| item.get_str("task_id"))
                .or_else(|| item.get_str("id"))
                .map(str::to_string);
            let hint = task_id.as_deref().and_then(|id| self.hints.get(id));
            let phase = item
                .get_str("status")
                .or_else(|| item.get_str("phase"))
                .map(status_to_phase)
                .unwrap_or(TaskPhase::Delegated);
            let receipt = item
                .get_str("receipt")
                .or_else(|| item.get_str("user_task_id"))
                .map(str::to_string)
                .or_else(|| hint.and_then(|h| h.user_task_id.clone()));

            records.push(DelegationRecord {
                refs: UpstreamReferences {
                    goal: item
                        .get_str("goal_id")
                        .map(str::to_string)
                        .or_else(|| hint.map(|h| h.goal_id.clone()))
                        .unwrap_or_default(),
                    session: session_id.to_string(),
                    task: task_id,
                    receipt,
                },
                phase,
                idempotency_key: item
                    .get_str("idempotency_key")
                    .map(str::to_string)
                    .or_else(|| hint.map(|h| h.idempotency_key.clone()))
                    .unwrap_or_default(),
                scope: item
                    .get_str("scope")
                    .map(str::to_string)
                    .or_else(|| hint.map(|h| h.scope.clone()))
                    .unwrap_or_default(),
                seq,
            });
        }
        Ok(records)
    }

    /// Read personal timeline entry count via `GET /api/v1/personal/{agent_id}/timeline`.
    pub fn get_timeline_count(&self) -> Result<usize, ServiceError> {
        let path = format!(
            "/api/v1/personal/{}/timeline",
            encode_path_segment(&self.agent_id)
        );
        let value = self.request_json("GET", &path, None, None, None)?;
        let count = value
            .get("items")
            .and_then(JsonValue::as_array)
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
        DelegationRecord {
            refs: UpstreamReferences {
                goal: hint.as_ref().map(|h| h.goal_id.clone()).unwrap_or_default(),
                session: hint
                    .as_ref()
                    .map(|h| h.session_id.clone())
                    .unwrap_or_default(),
                task: Some(run_id),
                receipt: receipt.or_else(|| hint.as_ref().and_then(|h| h.user_task_id.clone())),
            },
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
        let content = format!(
            "goal={} session={} trigger={} scope={}",
            request.goal_id, request.session_id, request.trigger_id, request.scope
        );
        let hint = UserTaskHint {
            intent: UserTaskIntent::New,
            alias: Some(request.trigger_id.clone()),
            target_id: None,
            summary: Some(format!("goal:{}", request.goal_id)),
        };
        let receipt = self.submit_personal_run(
            &content,
            &request.idempotency_key,
            Some(self.notification),
            Some(&hint),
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
        let receipt = if phase == TaskPhase::Verified {
            run.user_task_id
                .clone()
                .or_else(|| Some(run.run_id.clone()))
        } else {
            run.user_task_id.clone()
        };
        Ok(self.record_from_hint(run.run_id, phase, receipt))
    }

    fn cancel_task(&mut self, task_id: &str) -> Result<DelegationRecord, ServiceError> {
        let receipt = match self.steer_stop(task_id, None) {
            Ok(_) => None,
            Err(ServiceError::TaskNotFound { .. }) => {
                let cancelled = self.cancel_run(task_id)?;
                cancelled.user_task_id
            }
            Err(err) => return Err(err),
        };
        Ok(self.record_from_hint(task_id.to_string(), TaskPhase::Cancelled, receipt))
    }

    fn snapshot_session(&self, session_id: &str) -> Result<SessionSnapshot, ServiceError> {
        let records = self.get_session_events(session_id, 0)?;
        let latest_seq = records.iter().map(|r| r.seq).max().unwrap_or(0);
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
        self.get_session_events(session_id, after_seq)
    }
}

fn decode_response(
    status: u16,
    body: &[u8],
    task_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<JsonValue, ServiceError> {
    let text = std::str::from_utf8(body).map_err(|_| ServiceError::Transport {
        reason: "response body is not valid UTF-8".into(),
    })?;
    let parsed = if text.trim().is_empty() {
        JsonValue::Null
    } else {
        parse_json(text).map_err(|err| ServiceError::Transport {
            reason: format!("invalid JSON response: {err}"),
        })?
    };

    match status {
        200..=299 => Ok(parsed),
        401 => Err(ServiceError::Unauthorized {
            reason: extract_message(&parsed).unwrap_or_else(|| "unauthorized".into()),
        }),
        403 => Err(ServiceError::PermissionDenied {
            scope: "personal".into(),
            reason: extract_message(&parsed).unwrap_or_else(|| "forbidden".into()),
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
            reason: extract_message(&parsed).unwrap_or_else(|| "conflict".into()),
        }),
        code => Err(ServiceError::Transport {
            reason: format!(
                "unexpected HTTP status {code}: {}",
                extract_message(&parsed).unwrap_or_default()
            ),
        }),
    }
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
    Ok(RunReceipt {
        run_id,
        user_task_id: value.get_str("user_task_id").map(str::to_string),
        session_id: value.get_str("session_id").map(str::to_string),
        status: value.get_str("status").map(str::to_string),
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

fn require_non_empty(field: &'static str, value: &str) -> Result<(), ServiceError> {
    if value.trim().is_empty() {
        Err(ServiceError::EmptyField(field))
    } else {
        Ok(())
    }
}
