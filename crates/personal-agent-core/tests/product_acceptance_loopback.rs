//! Executable product-acceptance loopback fixture for real goal content,
//! dynamic target discovery, parent/child delegation, single-child cancel,
//! silent follow-up, and reconnect replay.
//!
//! NOTE: This test runs against an in-process synthetic HTTP/1.1 loopback
//! server simulating CueMesh `v0.18.0` contracts. It does NOT launch or verify
//! an official `cuemesh-v0.18.0` binary or Desktop native host consumer.
#![cfg(feature = "http-adapter")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use personal_agent_core::adapters::{CliClientAdapter, PanelClientAdapter, SurfaceClient};
use personal_agent_core::http_adapter::{
    CueMeshHttpAuthority, HttpAdapterConfig, MemoryUpdateRequest, NotificationMode,
    ScheduleRequest, SubagentAssignRequest,
};
use personal_agent_core::memory::{
    CorrectionAction, CorrectionRequest, MemoryCandidate, MemoryClass, MemoryProvenance,
    MemoryScope, MemorySharing, RecallDecision, RecallRejection, evaluate_recall,
};
use personal_agent_core::policy::{Decision, Goal, Trigger};
use personal_agent_core::projection::TaskPhase;
use personal_agent_core::service::{
    PersonalAgentService, ServiceError, TaskIntent, TaskIntentHint, TriggerResult,
};

const VALID_TOKEN: &str = "acceptance-loopback-token";
const ASSISTANT_ID: &str = "assistant-configured";

#[derive(Clone)]
struct ChildState {
    assign_key: String,
    child_session_id: String,
    child_run_id: String,
    parent_run_id: String,
    agent_id: String,
    label: String,
    status: String,
}

#[derive(Clone)]
struct EventEntry {
    seq: u64,
    session_id: String,
    run_id: String,
    user_task_id: String,
    parent_run_id: Option<String>,
    child_run_id: Option<String>,
    status: String,
}

#[derive(Default)]
struct AcceptanceState {
    next_run: u64,
    next_task: u64,
    next_child: u64,
    next_seq: u64,
    last_submitted_content: Option<String>,
    last_submitted_intent: Option<String>,
    runs: BTreeMap<String, (String, String, String)>, // run_id -> (session_id, user_task_id, status)
    children: BTreeMap<String, ChildState>,
    events: Vec<EventEntry>,
    inbox: Vec<String>,
    schedules: BTreeMap<String, bool>,
    memory_provenance: Vec<String>,
    memory_updates: Vec<String>,
    retired_memories: BTreeSet<String>,
    memory_versions: BTreeMap<String, String>,
    memory_id_bound_mutations: bool,
    memory_no_op_receipt: bool,
    memory_receipt_override: Option<String>,
    runtime_override: Option<String>,
    requests: usize,
    dispatch_count: usize,
}

struct AcceptanceServer {
    base_url: String,
    state: Arc<Mutex<AcceptanceState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AcceptanceServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(AcceptanceState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        serve_conn(&mut stream, &server_state);
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            state,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for AcceptanceServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_conn(stream: &mut TcpStream, state: &Arc<Mutex<AcceptanceState>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
            }
            Err(_) => return,
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    let mut auth = None;
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "authorization" {
                auth = Some(val.to_string());
            } else if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
            Err(_) => break,
        }
    }
    let body_str = String::from_utf8_lossy(&body[..content_len.min(body.len())]).to_string();
    let (status, resp_body) = route(state, method, target, auth.as_deref(), &body_str);
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn json_str<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn route(
    state: &Arc<Mutex<AcceptanceState>>,
    method: &str,
    target: &str,
    auth: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut guard = state.lock().expect("lock");
    guard.requests += 1;

    if auth != Some(&format!("Bearer {VALID_TOKEN}")) {
        return (401, r#"{"error":"unauthorized"}"#.into());
    }

    let path = target.split('?').next().unwrap_or(target);

    if method == "GET" && path == "/api/v1/runtime" {
        if let Some(override_body) = &guard.runtime_override {
            return (200, override_body.clone());
        }
        let flag = guard.memory_id_bound_mutations;
        let memory_revision = guard.memory_versions.len() as u64;
        return (
            200,
            format!(
                r#"{{"product":"CueMesh","version":"0.19.0","api_version":"v1","features":{{"memory_id_bound_mutations":{flag}}},"memory_revision":{memory_revision}}}"#
            ),
        );
    }
    let query = target.split('?').nth(1).unwrap_or("");

    if method == "GET" && path == "/api/v1/agents" {
        return (
            200,
            r#"{"agents":[
                {"id":"worker-alpha","name":"Alpha","type":"resident","status":"ready","capabilities":["brief.write","research"]},
                {"id":"worker-beta","name":"Beta","type":"runtime","status":"ready","capabilities":["brief.write","verify"]},
                {"id":"worker-offline","name":"Offline","type":"runtime","status":"offline","capabilities":["brief.write"]}
            ]}"#
            .into(),
        );
    }

    if method == "GET" && path == "/api/v1/runtimes" {
        return (
            200,
            r#"{"runtimes":[
                {"id":"rt-alpha","kind":"local","status":"ready","agent_ids":["worker-alpha"],"capabilities":["brief.write"]},
                {"id":"rt-beta","kind":"local","status":"ready","agent_ids":["worker-beta"],"capabilities":["brief.write"]},
                {"id":"rt-disabled","kind":"local","status":"disabled","agent_ids":["worker-offline"],"capabilities":["brief.write"]}
            ]}"#
            .into(),
        );
    }

    if method == "GET" && path == "/api/v1/bots" {
        return (
            200,
            r#"{"bots":[
                {"id":"bot-alpha","name":"Alpha Bot","agent_id":"worker-alpha","enabled":true,"status":"ready"},
                {"id":"bot-paused","name":"Paused Bot","agent_id":"worker-offline","enabled":false,"status":"ready"}
            ]}"#
            .into(),
        );
    }

    let runs_path = format!("/api/v1/personal/{ASSISTANT_ID}/runs");
    if method == "POST" && path == runs_path {
        guard.next_run += 1;
        guard.next_task += 1;
        guard.next_seq += 1;
        guard.dispatch_count += 1;
        let run_id = format!("run-{}", guard.next_run);
        let ut = json_str(body, "target_id")
            .map(str::to_string)
            .unwrap_or_else(|| format!("ut-{}", guard.next_task));
        let session_id = "sess-product".to_string();
        let silent = json_str(body, "notification") == Some("silent");
        guard.last_submitted_content = json_str(body, "content").map(str::to_string);
        guard.last_submitted_intent = json_str(body, "intent").map(str::to_string);

        let status = if silent { "completed" } else { "running" }.to_string();
        guard.runs.insert(
            run_id.clone(),
            (session_id.clone(), ut.clone(), status.clone()),
        );
        let seq = guard.next_seq;
        guard.events.push(EventEntry {
            seq,
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            user_task_id: ut.clone(),
            parent_run_id: None,
            child_run_id: None,
            status: status.clone(),
        });
        if !silent {
            guard.inbox.push(run_id.clone());
        }
        return (
            202,
            format!(
                r#"{{"id":"{run_id}","run_id":"{run_id}","user_task_id":"{ut}","session_id":"{session_id}","status":"{status}"}}"#
            ),
        );
    }

    if method == "POST" && path == "/api/v1/sessions/sess-product/subagents/assign" {
        // Strictly enforce CueMesh v0.18.0 AssignSubagentInput shape (deny_unknown_fields).
        if !body.contains("\"recipient\":{") || body.contains("\"prompt\":") {
            return (
                422,
                r#"{"error":"invalid AssignSubagentInput payload"}"#.into(),
            );
        }
        let Some(assign_key) = json_str(body, "key")
            .filter(|k| !k.trim().is_empty())
            .map(str::to_string)
        else {
            return (422, r#"{"error":"missing key"}"#.into());
        };
        if let Some(existing) = guard.children.values().find(|c| c.assign_key == assign_key) {
            return (
                200,
                format!(
                    r#"{{"children":[{{"proposal_id":"prop_{}","agent_id":"{}","session_id":"{}","run_id":"{}","label":"{}","status":"{}"}}]}}"#,
                    existing.child_run_id,
                    existing.agent_id,
                    existing.child_session_id,
                    existing.child_run_id,
                    existing.label,
                    existing.status
                ),
            );
        }
        guard.next_child += 1;
        guard.next_seq += 1;
        let n = guard.next_child;
        let child_session_id = format!("child-sess-{n}");
        let child_run_id = format!("child-run-{n}");
        let recipient_start = body.find("\"recipient\":{").unwrap_or(0);
        let recipient_slice = &body[recipient_start..];
        let agent_id = json_str(recipient_slice, "agent_id")
            .unwrap_or("")
            .to_string();
        let label = json_str(recipient_slice, "label")
            .unwrap_or(&agent_id)
            .to_string();
        let parent_run_id = json_str(body, "parent_run_id").unwrap_or("").to_string();
        guard.children.insert(
            child_session_id.clone(),
            ChildState {
                assign_key,
                child_session_id: child_session_id.clone(),
                child_run_id: child_run_id.clone(),
                parent_run_id: parent_run_id.clone(),
                agent_id: agent_id.clone(),
                label: label.clone(),
                status: "running".into(),
            },
        );
        let seq = guard.next_seq;
        guard.events.push(EventEntry {
            seq,
            session_id: "sess-product".into(),
            run_id: child_session_id.clone(),
            user_task_id: "ut-1".into(),
            parent_run_id: Some(parent_run_id.clone()),
            child_run_id: Some(child_session_id.clone()),
            status: "running".into(),
        });
        return (
            200,
            format!(
                r#"{{"children":[{{"proposal_id":"prop_{child_run_id}","agent_id":"{agent_id}","session_id":"{child_session_id}","run_id":"{child_run_id}","label":"{label}","status":"running"}}],"issue":null}}"#
            ),
        );
    }

    if method == "GET" && path.starts_with("/api/v1/runs/") && path.ends_with("/children") {
        let parent_id = path
            .trim_start_matches("/api/v1/runs/")
            .trim_end_matches("/children");
        let items: Vec<String> = guard
            .children
            .values()
            .filter(|c| c.parent_run_id == parent_id)
            .map(|c| {
                format!(
                    r#"{{"proposal_id":"prop_{}","agent_id":"{}","session_id":"{}","run_id":"{}","label":"{}","parent_run_id":"{}","status":"{}"}}"#,
                    c.child_run_id,
                    c.agent_id,
                    c.child_session_id,
                    c.child_run_id,
                    c.label,
                    c.parent_run_id,
                    c.status
                )
            })
            .collect();
        return (
            200,
            format!(
                r#"{{"children":[{}],"parent":"{parent_id}","run_id":"{parent_id}"}}"#,
                items.join(",")
            ),
        );
    }

    if method == "POST"
        && path.starts_with("/api/v1/sessions/sess-product/subagents/")
        && path.ends_with("/cancel")
    {
        let child_id = path
            .trim_start_matches("/api/v1/sessions/sess-product/subagents/")
            .trim_end_matches("/cancel");
        let Some(child) = guard.children.get_mut(child_id) else {
            return (404, r#"{"error":"child not found"}"#.into());
        };
        child.status = "cancelled".into();
        let parent_run_id = child.parent_run_id.clone();
        let child_run_id = child.child_run_id.clone();
        let label = child.label.clone();
        guard.next_seq += 1;
        let seq = guard.next_seq;
        guard.events.push(EventEntry {
            seq,
            session_id: "sess-product".into(),
            run_id: child_id.to_string(),
            user_task_id: "ut-1".into(),
            parent_run_id: Some(parent_run_id.clone()),
            child_run_id: Some(child_id.to_string()),
            status: "cancelled".into(),
        });
        return (
            200,
            format!(
                r#"{{"parent_session_id":"sess-product","session_id":"{child_id}","run_id":"{child_run_id}","cancelled_run_ids":["{child_run_id}"],"label":"{label}","cancelled":true,"status":"cancelled"}}"#
            ),
        );
    }

    if method == "GET" && path.starts_with("/api/v1/runs/") {
        let run_id = path.trim_start_matches("/api/v1/runs/");
        let Some((sess, ut, status)) = guard.runs.get_mut(run_id) else {
            return (404, r#"{"error":"run not found"}"#.into());
        };
        if *status == "running" {
            *status = "completed".into();
            let sess_c = sess.clone();
            let ut_c = ut.clone();
            guard.next_seq += 1;
            let seq = guard.next_seq;
            guard.events.push(EventEntry {
                seq,
                session_id: sess_c,
                run_id: run_id.to_string(),
                user_task_id: ut_c,
                parent_run_id: None,
                child_run_id: None,
                status: "completed".into(),
            });
        }
        let (sess, ut, status) = guard.runs.get(run_id).unwrap();
        return (
            200,
            format!(
                r#"{{"id":"{run_id}","session_id":"{sess}","user_task_id":"{ut}","status":"{status}"}}"#
            ),
        );
    }

    if method == "GET" && path == "/api/v1/sessions/sess-product/events.json" {
        let after: i64 = query
            .strip_prefix("after=")
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1);
        let items: Vec<String> = guard
            .events
            .iter()
            .filter(|e| e.session_id == "sess-product" && (e.seq as i64) > after)
            .map(|e| {
                let parent = e
                    .parent_run_id
                    .as_deref()
                    .map(|p| format!(r#","parent_run_id":"{p}""#))
                    .unwrap_or_default();
                let child = e
                    .child_run_id
                    .as_deref()
                    .map(|c| format!(r#","child_run_id":"{c}""#))
                    .unwrap_or_default();
                format!(
                    r#"{{"seq":{},"data":{{"run_id":"{}","user_task_id":"{}","status":"{}"{parent}{child}}}}}"#,
                    e.seq, e.run_id, e.user_task_id, e.status
                )
            })
            .collect();
        let next_after = guard.events.last().map(|e| e.seq as i64).unwrap_or(after);
        return (
            200,
            format!(
                r#"{{"events":[{}],"next_after":{next_after}}}"#,
                items.join(",")
            ),
        );
    }

    if method == "GET" && path == "/api/v1/inbox" {
        let items: Vec<String> = guard.inbox.iter().map(|i| format!(r#""{i}""#)).collect();
        return (200, format!(r#"{{"items":[{}]}}"#, items.join(",")));
    }

    if method == "POST" && path == format!("/api/v1/personal/{ASSISTANT_ID}/schedules") {
        let id = json_str(body, "id").unwrap_or("sched-1").to_string();
        let enabled = !body.contains("\"enabled\":false");
        guard.schedules.insert(id.clone(), enabled);
        return (200, format!(r#"{{"id":"{id}","enabled":{enabled}}}"#));
    }

    if method == "POST" && path == format!("/api/v1/personal/{ASSISTANT_ID}/memory/update") {
        let evt = json_str(body, "source_event_id").unwrap_or("").to_string();
        let action = json_str(body, "action").unwrap_or("").to_string();
        let captured_at = json_str(body, "captured_at").unwrap_or("").to_string();
        let target = json_str(body, "supersedes").unwrap_or("").to_string();
        let scope_key = format!(
            "{}|{}|{}",
            json_str(body, "account_id").unwrap_or(""),
            json_str(body, "project_id").unwrap_or(""),
            json_str(body, "agent_id").unwrap_or("")
        );
        let scoped_write = scope_key.contains(|c: char| c != '|');
        if !evt.is_empty() {
            guard.memory_provenance.push(evt.clone());
        }
        // The released CueMesh v0.19.0 memory-update handler only accepts
        // `remember`, `forget`, and `topic`. A future authority advertising
        // `features.memory_id_bound_mutations = true` additionally accepts
        // `correct` and `retire`. Reject unsupported actions so acceptance
        // tests detect a client sending an action the authority cannot apply.
        let allowed_actions = if guard.memory_id_bound_mutations {
            matches!(
                action.as_str(),
                "remember" | "forget" | "topic" | "correct" | "retire"
            )
        } else {
            matches!(action.as_str(), "remember" | "forget" | "topic")
        };
        if !allowed_actions {
            return (
                400,
                r#"{"error":"unsupported memory update action"}"#.into(),
            );
        }
        // Authority-side guards for provenance-scoped updates: reject stale
        // events, resurrecting retired memories, and cross-scope writes.
        let rejected = (scoped_write && guard.retired_memories.contains(&target))
            || guard.memory_versions.get(&target).is_some_and(|latest| {
                !captured_at.is_empty() && captured_at.as_str() < latest.as_str()
            })
            || (scoped_write && !scope_key.starts_with("acct-a|release-watch|"));
        if rejected {
            return (
                409,
                r#"{"error":"stale or out-of-scope memory update"}"#.into(),
            );
        }
        guard.memory_updates.push(body.to_string());
        if let Some(override_body) = &guard.memory_receipt_override {
            // Synthetic receipt mode does not advance authoritative state.
            return (200, override_body.clone());
        }
        guard
            .memory_versions
            .insert(target.clone(), captured_at.clone());
        if matches!(action.as_str(), "retire" | "forget") {
            guard.retired_memories.insert(target.clone());
        }
        let (invalidated, removed) = if guard.memory_no_op_receipt {
            (0, 0)
        } else {
            match action.as_str() {
                "correct" => (1, 0),
                "retire" | "forget" => (0, 1),
                _ => (0, 0),
            }
        };
        let revision = guard.memory_versions.len() as u64;
        return (
            200,
            format!(
                r#"{{"invalidated":{invalidated},"removed":{removed},"source_event_id":"{evt}","applied_id":"{target}","action":"{action}","revision":{revision}}}"#
            ),
        );
    }

    (404, r#"{"error":"not found"}"#.into())
}

#[test]
fn real_goal_rejects_missing_content_without_fabricating_identifiers() {
    let server = AcceptanceServer::start();
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        ASSISTANT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let mut service = PersonalAgentService::new(authority);

    let goal = Goal {
        id: "goal-weekly".into(),
        scope: "brief.write".into(),
        active: true,
        allow_proactive: true,
    };
    let trigger = Trigger {
        id: "trig-empty".into(),
        goal_id: "goal-weekly".into(),
        idempotency_key: "idem-empty-content".into(),
        requested_scope: "brief.write".into(),
        actionable: true,
    };

    let err = service
        .handle_trigger(&goal, "sess-product", &trigger)
        .expect_err("missing content must fail closed");
    assert_eq!(err, ServiceError::EmptyField("content"));
    assert_eq!(server.state.lock().unwrap().dispatch_count, 0);
}

#[test]
fn full_product_flow_discovery_lineage_single_child_cancel_and_quiet_followup() {
    let server = AcceptanceServer::start();
    let mut config = HttpAdapterConfig::loopback(&server.base_url, ASSISTANT_ID, VALID_TOKEN);
    config.notification = NotificationMode::Silent;
    let authority = CueMeshHttpAuthority::new(config).expect("adapter");
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    // 1. Dynamically discover eligible targets without hardcoding IDs.
    let targets = service
        .authority()
        .discover_eligible_targets(Some("brief.write"))
        .expect("discovery");
    assert_eq!(targets.agents.len(), 2);
    assert_eq!(targets.runtimes.len(), 2);
    assert_eq!(targets.bots.len(), 1);
    let primary_agent = &targets.agents[0].id;
    let secondary_agent = &targets.agents[1].id;

    let missing_cap = service
        .authority()
        .discover_eligible_targets(Some("nonexistent"))
        .expect("discovery nonexistent");
    assert!(missing_cap.agents.is_empty());
    assert!(missing_cap.runtimes.is_empty());
    assert!(missing_cap.bots.is_empty());

    // 2. User states real goal once with bounded context and explicit intent.
    let goal = Goal {
        id: "goal-brief".into(),
        scope: "brief.write".into(),
        active: true,
        allow_proactive: true,
    };
    let trigger = Trigger {
        id: "trig-start".into(),
        goal_id: "goal-brief".into(),
        idempotency_key: "idem-goal-1".into(),
        requested_scope: "brief.write".into(),
        actionable: true,
    };
    let mismatched_target = service.handle_goal_trigger(
        &goal,
        "sess-product",
        &trigger,
        "Draft the weekly engineering digest",
        None,
        None,
        None,
        Some(primary_agent),
    );
    assert!(matches!(
        mismatched_target,
        Err(ServiceError::Conflict { .. })
    ));
    let unsupported_parent = service.handle_goal_trigger(
        &goal,
        "sess-product",
        &trigger,
        "Draft the weekly engineering digest",
        None,
        None,
        Some("run-nonexistent-parent"),
        None,
    );
    assert!(matches!(
        unsupported_parent,
        Err(ServiceError::Conflict { .. })
    ));
    assert_eq!(server.state.lock().unwrap().dispatch_count, 0);

    let delegated = service
        .handle_goal_trigger(
            &goal,
            "sess-product",
            &trigger,
            "Draft the weekly engineering digest",
            Some("Focus on merged PRs and open blockers"),
            Some(TaskIntentHint {
                intent: TaskIntent::New,
                alias: Some("digest".into()),
                target_id: None,
                summary: Some("Weekly digest".into()),
            }),
            None,
            Some(ASSISTANT_ID),
        )
        .expect("goal submit");
    let (parent_run_id, user_task_id) = match delegated {
        TriggerResult::Delegated { outcome, record } => {
            assert_eq!(outcome.decision, Decision::ProposeDelegation);
            (
                record.refs.task.expect("parent run id"),
                record.user_task_id.expect("user task id"),
            )
        }
        other => panic!("expected delegation, got {other:?}"),
    };
    assert_eq!(user_task_id, "ut-1");
    {
        let st = server.state.lock().unwrap();
        let sent = st.last_submitted_content.as_deref().unwrap_or("");
        assert!(sent.contains("Draft the weekly engineering digest"));
        assert!(sent.contains("Focus on merged PRs and open blockers"));
        assert_eq!(st.last_submitted_intent.as_deref(), Some("new"));
    }

    // 3. Delegate two child runs under the parent run and verify lineage.
    let child_one = service
        .authority()
        .assign_subagent(&SubagentAssignRequest {
            session_id: "sess-product".into(),
            agent_id: primary_agent.clone(),
            prompt: "Summarize merged PRs".into(),
            parent_run_id: parent_run_id.clone(),
            idempotency_key: Some("idem-child-1".into()),
        })
        .expect("assign child 1");
    let child_two = service
        .authority()
        .assign_subagent(&SubagentAssignRequest {
            session_id: "sess-product".into(),
            agent_id: secondary_agent.clone(),
            prompt: "Summarize open blockers".into(),
            parent_run_id: parent_run_id.clone(),
            idempotency_key: Some("idem-child-2".into()),
        })
        .expect("assign child 2");
    let missing_key = service.authority().assign_subagent(&SubagentAssignRequest {
        session_id: "sess-product".into(),
        agent_id: primary_agent.clone(),
        prompt: "Summarize merged PRs".into(),
        parent_run_id: parent_run_id.clone(),
        idempotency_key: None,
    });
    assert!(matches!(
        missing_key,
        Err(ServiceError::EmptyField("idempotency_key"))
    ));

    let child_one_replayed = service
        .authority()
        .assign_subagent(&SubagentAssignRequest {
            session_id: "sess-product".into(),
            agent_id: primary_agent.clone(),
            prompt: "Summarize merged PRs".into(),
            parent_run_id: parent_run_id.clone(),
            idempotency_key: Some("idem-child-1".into()),
        })
        .expect("replay child 1");
    assert_eq!(child_one_replayed.child_id, child_one.child_id);
    assert_eq!(child_one_replayed.run_id, child_one.run_id);
    assert_ne!(child_one.child_id, child_two.child_id);
    assert_ne!(child_one.run_id, child_two.run_id);

    let children = service
        .authority()
        .list_run_children(&parent_run_id)
        .expect("list children");
    assert_eq!(children.len(), 2);

    // 4. Cancel ONLY the first child; sibling and parent remain untouched.
    let cancelled_child = service
        .authority()
        .cancel_subagent("sess-product", &child_one.child_id, Some("idem-cancel-c1"))
        .expect("cancel child 1");
    assert!(cancelled_child.is_confirmed_cancelled());
    let children_after = service
        .authority()
        .list_run_children(&parent_run_id)
        .expect("list children after cancel");
    let c2_after = children_after
        .iter()
        .find(|c| c.child_id == child_two.child_id)
        .expect("sibling present");
    assert_eq!(c2_after.status.as_deref(), Some("running"));

    // 5. Silent follow-up, disabled schedule, and provenance memory update.
    let before_inbox = service.authority().get_inbox_summary().unwrap().item_count;
    assert_eq!(before_inbox, 0);
    let enabled = service
        .authority()
        .save_schedule(&ScheduleRequest {
            id: "digest-paused".into(),
            name: "Paused Digest".into(),
            schedule_expr: "0 9 * * 1".into(),
            prompt: "Check digest".into(),
            enabled: false,
        })
        .expect("save disabled schedule");
    assert!(!enabled);
    let mem = service
        .authority()
        .update_memory(&MemoryUpdateRequest {
            action: "remember".into(),
            content: "Prefer concise bullet summaries".into(),
            source_event_id: Some("evt-digest-1".into()),
            supersedes: None,
        })
        .expect("memory update");
    assert_eq!(mem.source_event_id.as_deref(), Some("evt-digest-1"));

    // 6. Quiet no-change trigger emits zero HTTP requests.
    let reqs_before_quiet = server.state.lock().unwrap().requests;
    let mut quiet_trigger = trigger;
    quiet_trigger.actionable = false;
    let quiet = service
        .handle_goal_trigger(
            &goal,
            "sess-product",
            &quiet_trigger,
            "No-op check",
            None,
            None,
            None,
            None,
        )
        .expect("quiet outcome");
    assert!(matches!(quiet, TriggerResult::NoAction { .. }));
    assert_eq!(server.state.lock().unwrap().requests, reqs_before_quiet);

    // 7. Two independent clients replay via cursor without duplicate dispatch.
    let verified = service.verify(&parent_run_id).expect("verify parent");
    assert_eq!(verified.phase, TaskPhase::Verified);
    assert_eq!(verified.refs.task.as_deref(), Some(parent_run_id.as_str()));
    let replayed = service
        .replay_since_cursor("sess-product", None)
        .expect("replay events");
    assert_eq!(replayed.len(), 4);
    assert!(replayed.iter().all(|e| {
        e.refs.task.as_deref() != Some(parent_run_id.as_str()) || e.phase != TaskPhase::Cancelled
    }));
    let parent_event = replayed
        .iter()
        .find(|e| e.refs.task.as_deref() == Some(parent_run_id.as_str()))
        .expect("parent event present");
    assert_eq!(parent_event.phase, TaskPhase::Verified);
    let cancelled_event = replayed
        .iter()
        .rev()
        .find(|e| e.child_run_id.as_deref() == Some(child_one.child_id.as_str()))
        .expect("child-1 cancel event present");
    assert_eq!(
        cancelled_event.refs.task.as_deref(),
        Some(child_one.child_id.as_str())
    );
    assert_eq!(
        cancelled_event.parent_run_id.as_deref(),
        Some(parent_run_id.as_str())
    );
    assert_eq!(cancelled_event.phase, TaskPhase::Cancelled);

    assert_eq!(cli.reconnect(&service, "sess-product").unwrap(), 4);
    assert_eq!(panel.reconnect(&service, "sess-product").unwrap(), 4);
    let cli_latest = cli.current_projection().unwrap();
    let panel_latest = panel.current_projection().unwrap();
    assert!(cli_latest.shares_identities_with(panel_latest));
    assert_eq!(
        cli_latest.refs.task.as_deref(),
        Some(child_one.child_id.as_str())
    );
    assert_eq!(cli_latest.phase, TaskPhase::Cancelled);
    let c1_after = children_after
        .iter()
        .find(|c| c.child_id == child_one.child_id)
        .expect("cancelled child present");
    assert_eq!(c1_after.status.as_deref(), Some("cancelled"));
    assert_eq!(server.state.lock().unwrap().dispatch_count, 1);
}

fn scoped_candidate(
    id: &str,
    content: &str,
    class: MemoryClass,
    sharing: MemorySharing,
    scope: &MemoryScope,
    source_ref: &str,
    retired: bool,
) -> MemoryCandidate {
    MemoryCandidate {
        id: id.into(),
        content: content.into(),
        class,
        provenance: MemoryProvenance {
            source_ref: source_ref.into(),
            captured_at: "2027-01-01T00:00:00Z".into(),
            scope: scope.clone(),
            sharing,
        },
        task_id: None,
        task_revision: None,
        superseded_by: None,
        retired,
    }
}

#[test]
fn provenance_scoped_recall_correction_and_goal_continuity_across_two_clients() {
    let server = AcceptanceServer::start();
    server.state.lock().unwrap().memory_id_bound_mutations = true;
    let client_a = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        ASSISTANT_ID,
        VALID_TOKEN,
    ))
    .expect("client A authority");
    let client_b = client_a.clone();
    let mut service_a = PersonalAgentService::new(client_a.clone());

    let scope_a1 = MemoryScope::new("acct-a", "release-watch", "assistant-configured");
    let scope_a2 = MemoryScope::new("acct-a", "release-watch", "assistant-other");
    let scope_b1 = MemoryScope::new("acct-b", "release-watch", "assistant-configured");

    let approved = scoped_candidate(
        "mem-a1",
        "Prefer concise bullet summaries",
        MemoryClass::UserApproved,
        MemorySharing::PersonalCloud,
        &scope_a1,
        "evt-approval-1",
        false,
    );
    let observation = scoped_candidate(
        "mem-obs",
        "Observed preference: prefer verbose prose",
        MemoryClass::Observation,
        MemorySharing::PersonalCloud,
        &scope_a1,
        "evt-observation-1",
        false,
    );
    let retired = scoped_candidate(
        "mem-retired",
        "Old formatting preference",
        MemoryClass::UserApproved,
        MemorySharing::LocalOnly,
        &scope_a1,
        "evt-old-1",
        true,
    );
    let same_named_other_project = scoped_candidate(
        "mem-a2",
        "Prefer detailed prose",
        MemoryClass::UserApproved,
        MemorySharing::LocalOnly,
        &scope_a2,
        "evt-approval-2",
        false,
    );
    let other_account = scoped_candidate(
        "mem-b1",
        "Prefer paragraph summaries for account B",
        MemoryClass::UserApproved,
        MemorySharing::TeamShared,
        &scope_b1,
        "evt-approval-b",
        false,
    );

    // Client A recalls only its own account/project/agent approved fact with explanation.
    let recalled = evaluate_recall(&approved, &scope_a1, None);
    match recalled {
        RecallDecision::Recall { explanation } => {
            assert_eq!(explanation.memory_id, "mem-a1");
            assert_eq!(explanation.source_ref, "evt-approval-1");
            assert_eq!(explanation.sharing, MemorySharing::PersonalCloud);
            assert_eq!(explanation.scope, scope_a1);
        }
        other => panic!("expected scoped recall, got {other:?}"),
    }
    assert_eq!(
        evaluate_recall(&observation, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::ObservationNotPromoted
        }
    );
    assert_eq!(
        evaluate_recall(&retired, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::Retired
        }
    );
    assert_eq!(
        evaluate_recall(&same_named_other_project, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::ScopeMismatch
        }
    );
    assert_eq!(
        evaluate_recall(&other_account, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::ScopeMismatch
        }
    );
    assert!(matches!(
        evaluate_recall(&same_named_other_project, &scope_a2, None),
        RecallDecision::Recall { .. }
    ));
    assert!(matches!(
        evaluate_recall(&other_account, &scope_b1, None),
        RecallDecision::Recall { .. }
    ));

    // Client B delivers an explicit user correction for the same memory identity
    // without broadening the original sharing policy.
    let correction = client_b
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Correct,
            target_id: "mem-a1".into(),
            content: "Prefer concise numbered bullets".into(),
            source_event_id: "evt-correction-1".into(),
            captured_at: "2027-01-01T00:00:02Z".into(),
            scope: scope_a1.clone(),
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-correction-1".into(),
        })
        .expect("client B correction");
    assert_eq!(
        correction.source_event_id.as_deref(),
        Some("evt-correction-1")
    );
    let updates = server.state.lock().unwrap().memory_updates.clone();
    let last = updates.last().expect("memory update sent");
    assert!(last.contains(r#""supersedes":"mem-a1""#));
    assert!(last.contains(r#""sharing":"personal_cloud""#));
    assert!(last.contains(r#""account_id":"acct-a""#));
    assert!(last.contains(r#""project_id":"release-watch""#));
    assert!(last.contains(r#""agent_id":"assistant-configured""#));
    assert!(last.contains(r#""action":"correct""#));
    assert!(last.contains(r#""content":"Prefer concise numbered bullets""#));

    // A late, older event must not overwrite the newer correction or broaden sharing.
    let reqs_before_stale = server.state.lock().unwrap().requests;
    let stale = client_a.correct_memory(&CorrectionRequest {
        action: CorrectionAction::Correct,
        target_id: "mem-a1".into(),
        content: "Prefer old verbose prose".into(),
        source_event_id: "evt-stale-0".into(),
        captured_at: "2027-01-01T00:00:00Z".into(),
        scope: scope_a1.clone(),
        sharing: MemorySharing::TeamShared,
        source_ref: "evt-stale-0".into(),
    });
    assert!(matches!(stale, Err(ServiceError::Conflict { .. })));
    // One read-only capability preflight plus one rejected mutation POST.
    assert_eq!(server.state.lock().unwrap().requests, reqs_before_stale + 2);
    assert_eq!(
        server.state.lock().unwrap().memory_updates.last(),
        updates.last()
    );

    let corrected = scoped_candidate(
        "mem-a1",
        "Prefer concise numbered bullets",
        MemoryClass::UserApproved,
        MemorySharing::PersonalCloud,
        &scope_a1,
        "evt-correction-1",
        false,
    );
    assert!(matches!(
        evaluate_recall(&corrected, &scope_a1, None),
        RecallDecision::Recall { .. }
    ));
    assert_eq!(
        evaluate_recall(&retired, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::Retired
        }
    );

    // Retire path must not accept replacement content, and cross-agent scope
    // must be rejected before any HTTP request is sent.
    let reqs_before_reject = server.state.lock().unwrap().requests;
    assert!(matches!(
        client_b.correct_memory(&CorrectionRequest {
            action: CorrectionAction::Retire,
            target_id: "retire-me".into(),
            content: "sneaky new fact".into(),
            source_event_id: "evt-retire-bad".into(),
            captured_at: "2027-01-01T00:00:03Z".into(),
            scope: scope_a1.clone(),
            sharing: MemorySharing::LocalOnly,
            source_ref: "evt-retire-bad".into(),
        }),
        Err(ServiceError::Conflict { .. })
    ));
    assert!(matches!(
        client_b.correct_memory(&CorrectionRequest {
            action: CorrectionAction::Correct,
            target_id: "mem-a1".into(),
            content: "Cross-agent correction".into(),
            source_event_id: "evt-wrong-agent".into(),
            captured_at: "2027-01-01T00:00:04Z".into(),
            scope: scope_a2.clone(),
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-wrong-agent".into(),
        }),
        Err(ServiceError::Conflict { .. })
    ));
    assert_eq!(server.state.lock().unwrap().requests, reqs_before_reject);
    client_b
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Retire,
            target_id: "retire-me".into(),
            content: String::new(),
            source_event_id: "evt-retire-1".into(),
            captured_at: "2027-01-01T00:00:03Z".into(),
            scope: scope_a1.clone(),
            sharing: MemorySharing::LocalOnly,
            source_ref: "evt-retire-1".into(),
        })
        .expect("explicit retirement");
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .retired_memories
            .contains("retire-me")
    );

    // Goal continuity: one goal with two similarly named goals across accounts
    // produces exactly one follow-up for the current task revision on reconnect.
    let goal = Goal {
        id: "goal-release-watch".into(),
        scope: "brief.write".into(),
        active: true,
        allow_proactive: true,
    };
    let trigger = Trigger {
        id: "trig-due".into(),
        goal_id: goal.id.clone(),
        idempotency_key: "idem-due-r3".into(),
        requested_scope: goal.scope.clone(),
        actionable: true,
    };
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();
    cli.disconnect();
    assert!(matches!(
        service_a
            .handle_goal_trigger(
                &goal,
                "sess-product",
                &trigger,
                "Check release evidence",
                None,
                None,
                None,
                None,
            )
            .expect("delegation"),
        TriggerResult::Delegated { .. }
    ));
    assert_eq!(server.state.lock().unwrap().dispatch_count, 1);

    let current_goal = scoped_candidate(
        "goal-r3",
        "Watch release v0.1.0",
        MemoryClass::CurrentGoal,
        MemorySharing::PersonalCloud,
        &scope_a1,
        "evt-goal-r3",
        false,
    );
    let mut stale_goal = current_goal.clone();
    stale_goal.task_id = Some("task-r3".into());
    stale_goal.task_revision = Some(2);
    let mut current_with_revision = current_goal;
    current_with_revision.task_id = Some("task-r3".into());
    current_with_revision.task_revision = Some(3);
    assert_eq!(
        evaluate_recall(&stale_goal, &scope_a1, Some(3)),
        RecallDecision::Reject {
            reason: RecallRejection::StaleTaskRevision {
                expected: 2,
                current: 3
            }
        }
    );
    assert_eq!(
        evaluate_recall(&current_with_revision, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::MissingCurrentTaskRevision
        }
    );
    let mut task_bound_without_revision = current_with_revision.clone();
    task_bound_without_revision.task_revision = None;
    assert_eq!(
        evaluate_recall(&task_bound_without_revision, &scope_a1, Some(3)),
        RecallDecision::Reject {
            reason: RecallRejection::MissingCurrentTaskRevision
        }
    );
    assert_eq!(
        evaluate_recall(&task_bound_without_revision, &scope_a1, None),
        RecallDecision::Reject {
            reason: RecallRejection::MissingCurrentTaskRevision
        }
    );
    assert!(matches!(
        evaluate_recall(&current_with_revision, &scope_a1, Some(3)),
        RecallDecision::Recall { .. }
    ));
    assert_eq!(
        evaluate_recall(&current_with_revision, &scope_b1, Some(3)),
        RecallDecision::Reject {
            reason: RecallRejection::ScopeMismatch
        }
    );

    assert_eq!(cli.reconnect(&service_a, "sess-product").unwrap(), 1);
    assert_eq!(panel.reconnect(&service_a, "sess-product").unwrap(), 1);
    assert_eq!(
        cli.current_projection().unwrap().refs,
        panel.current_projection().unwrap().refs
    );
    assert_eq!(server.state.lock().unwrap().dispatch_count, 1);
}

/// Synthetic negative contract test: released CueMesh `v0.19.0` only supports
/// `remember`/`forget`/`topic` and treats `forget` content as a keyword, so
/// ID-bound corrections must fail closed before any mutation request. No real
/// memory or account is contacted.
#[test]
fn id_bound_memory_mutations_fail_closed_on_released_v0190_authority() {
    let server = AcceptanceServer::start();
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        ASSISTANT_ID,
        VALID_TOKEN,
    ))
    .expect("authority");
    let scope = MemoryScope::new("acct-a", "release-watch", "assistant-configured");
    let cases = [
        (CorrectionAction::Correct, "Updated preference"),
        (CorrectionAction::Retire, ""),
        (CorrectionAction::Forget, ""),
    ];
    let requests_before = server.state.lock().unwrap().requests;

    for (action, content) in cases {
        let err = authority
            .correct_memory(&CorrectionRequest {
                action,
                target_id: "mem-a1".into(),
                content: content.into(),
                source_event_id: format!("evt-released-{action:?}"),
                captured_at: "2027-01-01T00:00:10Z".into(),
                scope: scope.clone(),
                sharing: MemorySharing::PersonalCloud,
                source_ref: "evt-released".into(),
            })
            .expect_err("released v0.19.0 authority must reject ID-bound mutations");
        assert!(
            matches!(
                err,
                ServiceError::UnsupportedCapability {
                    capability: "memory.id_bound_mutations",
                    applied_id: None,
                    ..
                }
            ),
            "expected pre-mutation UnsupportedCapability, got {err:?}"
        );
    }

    // Only the three read-only runtime preflights were sent; zero mutation POSTs.
    assert_eq!(server.state.lock().unwrap().requests, requests_before + 3);
    assert!(server.state.lock().unwrap().memory_updates.is_empty());
    assert!(server.state.lock().unwrap().retired_memories.is_empty());

    // A released-authority fixture that enforces its documented action set must
    // reject `correct` if the client ever bypasses the capability preflight.
    // This ensures the fixture itself detects unsupported correction actions.
    let direct_body = r#"{"action":"correct","content":"Updated preference","supersedes":"mem-a1","source_event_id":"evt-direct-correct","captured_at":"2027-01-01T00:00:10Z","account_id":"acct-a","project_id":"release-watch","agent_id":"assistant-configured","sharing":"personal_cloud"}"#;
    let request = format!(
        "POST /api/v1/personal/{ASSISTANT_ID}/memory/update HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {VALID_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{direct_body}",
        direct_body.len()
    );
    let mut stream = TcpStream::connect(server.base_url.trim_start_matches("http://"))
        .expect("direct loopback connection");
    stream.write_all(request.as_bytes()).expect("write request");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read response");
    assert!(
        raw.starts_with("HTTP/1.1 400 "),
        "released authority must reject `correct`: {raw}"
    );
    assert!(server.state.lock().unwrap().memory_updates.is_empty());

    // Even a future-compatible authority advertising the flag must never turn a
    // zero-receipt HTTP 200 into a reported successful mutation, nor claim the
    // requested ID was applied without authoritative proof.
    server.state.lock().unwrap().memory_id_bound_mutations = true;
    server.state.lock().unwrap().memory_no_op_receipt = true;
    let err = authority
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Forget,
            target_id: "mem-a1".into(),
            content: String::new(),
            source_event_id: "evt-noop-receipt".into(),
            captured_at: "2027-01-01T00:00:11Z".into(),
            scope: scope.clone(),
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-noop-receipt".into(),
        })
        .expect_err("zero-receipt HTTP 200 must fail closed");
    assert!(
        matches!(
            err,
            ServiceError::UnsupportedCapability {
                capability: "memory.id_bound_mutations",
                applied_id: None,
                ..
            }
        ),
        "expected UnsupportedCapability without unproven applied ID, got {err:?}"
    );
    server.state.lock().unwrap().memory_no_op_receipt = false;
}

/// Synthetic negative contract test for future-compatible authorities: a
/// positive `invalidated`/`removed` count alone is never proof that the
/// requested memory identity, action, and authoritative revision were applied.
/// No real memory or account is contacted.
#[test]
fn id_bound_memory_receipt_requires_matching_target_action_and_revision() {
    let server = AcceptanceServer::start();
    server.state.lock().unwrap().memory_id_bound_mutations = true;
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        ASSISTANT_ID,
        VALID_TOKEN,
    ))
    .expect("authority");
    let scope = MemoryScope::new("acct-a", "release-watch", "assistant-configured");
    let valid = r#"{"invalidated":1,"removed":0,"source_event_id":"evt-proof","applied_id":"mem-a1","action":"correct","revision":1}"#;
    let negative_receipts = [
        (
            "missing target ID",
            r#"{"invalidated":1,"removed":0,"source_event_id":"evt-proof","action":"correct","revision":1}"#,
            None,
        ),
        (
            "mismatched target ID",
            r#"{"invalidated":1,"removed":0,"source_event_id":"evt-proof","applied_id":"mem-other","action":"correct","revision":1}"#,
            Some("mem-other"),
        ),
        (
            "mismatched action",
            r#"{"invalidated":0,"removed":1,"source_event_id":"evt-proof","applied_id":"mem-a1","action":"retire","revision":1}"#,
            Some("mem-a1"),
        ),
        (
            "missing revision",
            r#"{"invalidated":1,"removed":0,"source_event_id":"evt-proof","applied_id":"mem-a1","action":"correct"}"#,
            Some("mem-a1"),
        ),
        (
            "mismatched revision",
            r#"{"invalidated":1,"removed":0,"source_event_id":"evt-proof","applied_id":"mem-a1","action":"correct","revision":2}"#,
            Some("mem-a1"),
        ),
    ];

    let mut seq = 0;
    for (label, receipt, expected_applied_id) in negative_receipts {
        seq += 1;
        server.state.lock().unwrap().memory_receipt_override = Some(receipt.into());
        let err = authority
            .correct_memory(&CorrectionRequest {
                action: CorrectionAction::Correct,
                target_id: "mem-a1".into(),
                content: "Prefer concise numbered bullets".into(),
                source_event_id: format!("evt-proof-{seq}"),
                captured_at: format!("2027-01-01T00:00:{seq:02}Z"),
                scope: scope.clone(),
                sharing: MemorySharing::PersonalCloud,
                source_ref: format!("evt-proof-{seq}"),
            })
            .expect_err("mismatched authoritative receipt must fail closed");
        assert!(
            matches!(
                err,
                ServiceError::UnsupportedCapability {
                    capability: "memory.id_bound_mutations",
                    ..
                }
            ),
            "{label}: expected UnsupportedCapability, got {err:?}"
        );
        match (&err, expected_applied_id) {
            (ServiceError::UnsupportedCapability { applied_id, .. }, Some(expected)) => {
                assert_eq!(applied_id.as_deref(), Some(expected), "{label}")
            }
            (ServiceError::UnsupportedCapability { applied_id, .. }, None) => {
                assert_eq!(applied_id, &None, "{label}")
            }
            _ => unreachable!(),
        }
    }

    // A fully matching authoritative receipt succeeds and carries its proof.
    server.state.lock().unwrap().memory_receipt_override = Some(valid.into());
    let ok = authority
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Correct,
            target_id: "mem-a1".into(),
            content: "Prefer concise numbered bullets".into(),
            source_event_id: "evt-proof-ok".into(),
            captured_at: "2027-01-01T00:00:20Z".into(),
            scope,
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-proof-ok".into(),
        })
        .expect("matching authoritative receipt");
    assert_eq!(ok.invalidated, 1);
    assert_eq!(ok.removed, 0);
    assert_eq!(ok.applied_id.as_deref(), Some("mem-a1"));
    assert_eq!(ok.revision, Some(1));
    assert_eq!(ok.source_event_id.as_deref(), Some("evt-proof"));
}

/// Synthetic negative contract test: a capability flag without an authoritative
/// numeric `memory_revision` cannot prove which revision a subsequent receipt
/// applied, so the mutation is refused before any `POST`.
#[test]
fn id_bound_memory_requires_authoritative_revision_preflight() {
    let server = AcceptanceServer::start();
    server.state.lock().unwrap().memory_id_bound_mutations = true;
    server.state.lock().unwrap().memory_no_op_receipt = false;
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        ASSISTANT_ID,
        VALID_TOKEN,
    ))
    .expect("authority");
    let scope = MemoryScope::new("acct-a", "release-watch", "assistant-configured");
    let missing_revision = r#"{"product":"CueMesh","version":"0.19.0","api_version":"v1","features":{"memory_id_bound_mutations":true}}"#;
    server.state.lock().unwrap().runtime_override = Some(missing_revision.into());
    let requests_before = server.state.lock().unwrap().requests;

    let err = authority
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Correct,
            target_id: "mem-a1".into(),
            content: "Prefer concise numbered bullets".into(),
            source_event_id: "evt-no-rev-preflight".into(),
            captured_at: "2027-01-01T00:00:30Z".into(),
            scope: scope.clone(),
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-no-rev-preflight".into(),
        })
        .expect_err("missing authoritative memory_revision must fail closed");
    assert!(
        matches!(
            err,
            ServiceError::UnsupportedCapability {
                capability: "memory.id_bound_mutations",
                applied_id: None,
                ..
            }
        ),
        "expected pre-mutation UnsupportedCapability, got {err:?}"
    );
    assert_eq!(server.state.lock().unwrap().requests, requests_before + 1);
    assert!(server.state.lock().unwrap().memory_updates.is_empty());

    // After the preflight advertises a numeric revision, the matching receipt succeeds.
    server.state.lock().unwrap().runtime_override = None;
    let ok = authority
        .correct_memory(&CorrectionRequest {
            action: CorrectionAction::Correct,
            target_id: "mem-a1".into(),
            content: "Prefer concise numbered bullets".into(),
            source_event_id: "evt-rev-preflight-ok".into(),
            captured_at: "2027-01-01T00:00:31Z".into(),
            scope,
            sharing: MemorySharing::PersonalCloud,
            source_ref: "evt-rev-preflight-ok".into(),
        })
        .expect("authoritative revision preflight");
    assert_eq!(ok.applied_id.as_deref(), Some("mem-a1"));
    assert_eq!(ok.revision, Some(1));
}
