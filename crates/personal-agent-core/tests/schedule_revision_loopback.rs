//! Deterministic loopback tests for conditional schedule revision negotiation.
//!
//! NOTE: These tests run against an in-process synthetic HTTP/1.1 loopback
//! server simulating both legacy CueMesh `v0.18.0` (no `revision`) and the
//! verified CueMesh `#337` candidate schedule revision contract. They do NOT
//! launch a real CueMesh binary or claim published `v0.19.0` compatibility.
#![cfg(feature = "http-adapter")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use personal_agent_core::http_adapter::{CueMeshHttpAuthority, HttpAdapterConfig, ScheduleRequest};
use personal_agent_core::policy::{
    Decision, Goal, ReleaseWatchEvidence, RevisionedGoal, RevisionedTrigger, Trigger,
};
use personal_agent_core::service::{PersonalAgentService, ServiceError, TriggerResult};

const VALID_TOKEN: &str = "loopback-schedule-token";
const AGENT_ID: &str = "assistant-fixture";

#[derive(Clone)]
struct SimSchedule {
    id: String,
    name: String,
    schedule_expr: String,
    prompt: String,
    enabled: bool,
    revision: u64,
    last_run_id: Option<String>,
    run_count: u64,
}

#[derive(Clone)]
struct SimRun {
    run_id: String,
    user_task_id: String,
    session_id: String,
    status: String,
    schedule_revision: Option<u64>,
}

struct SimState {
    legacy_mode: bool,
    schedules: BTreeMap<String, SimSchedule>,
    runs: BTreeMap<String, SimRun>,
    by_idempotency: BTreeMap<String, String>,
    inbox_items: Vec<String>,
    next_run: u64,
    auto_dispatches: usize,
}

struct SimServer {
    base_url: String,
    state: Arc<Mutex<SimState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SimServer {
    fn start(legacy_mode: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(SimState {
            legacy_mode,
            schedules: BTreeMap::new(),
            runs: BTreeMap::new(),
            by_idempotency: BTreeMap::new(),
            inbox_items: Vec::new(),
            next_run: 0,
            auto_dispatches: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let server_state = Arc::clone(&state);
        let server_stop = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        handle_conn(&mut stream, &server_state);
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

impl Drop for SimServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_conn(stream: &mut TcpStream, state: &Arc<Mutex<SimState>>) {
    let mut buf = Vec::new();
    let mut temp = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut temp) {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&temp[..n]);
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

    let mut auth: Option<String> = None;
    let mut idem_key: Option<String> = None;
    let mut content_len: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "authorization" {
                auth = Some(val.to_string());
            } else if key == "idempotency-key" {
                idem_key = Some(val.to_string());
            } else if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_len {
        match stream.read(&mut temp) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&temp[..n]),
            Err(_) => break,
        }
    }
    body.truncate(content_len);
    let body_str = String::from_utf8_lossy(&body).to_string();

    let expected_auth = format!("Bearer {VALID_TOKEN}");
    if auth.as_deref() != Some(expected_auth.as_str()) {
        write_response(stream, 401, r#"{"error":"invalid bearer token"}"#);
        return;
    }

    let schedules_path = format!("/api/v1/personal/{AGENT_ID}/schedules");
    let runs_path = format!("/api/v1/personal/{AGENT_ID}/runs");
    let run_prefix = format!("{schedules_path}/");

    let mut st = state.lock().expect("lock state");

    if method == "GET" && target == schedules_path {
        let json = schedules_json(&st);
        write_response(stream, 200, &json);
        return;
    }

    if method == "POST" && target == schedules_path {
        let id = extract_json_string(&body_str, "id").unwrap_or_default();
        let name = extract_json_string(&body_str, "name").unwrap_or_default();
        let schedule_expr = extract_json_string(&body_str, "schedule_expr").unwrap_or_default();
        let prompt = extract_json_string(&body_str, "prompt").unwrap_or_default();
        let enabled = extract_json_bool(&body_str, "enabled").unwrap_or(false);
        let expected_rev = extract_json_u64(&body_str, "expected_revision");

        if !st.legacy_mode {
            if let Some(existing) = st.schedules.get(&id) {
                if let Some(expected) = expected_rev
                    && expected != existing.revision
                {
                    let msg = format!(
                        r#"{{"error":"schedule '{id}' revision mismatch: expected {expected}, current {}","revision":{}}}"#,
                        existing.revision, existing.revision
                    );
                    write_response(stream, 409, &msg);
                    return;
                }
            } else if let Some(expected) = expected_rev
                && expected != 0
            {
                let msg = format!(
                    r#"{{"error":"schedule '{id}' does not exist: expected revision {expected}, current 0","revision":0}}"#
                );
                write_response(stream, 409, &msg);
                return;
            }
        }

        if let Some(existing) = st.schedules.get_mut(&id) {
            let changed = existing.name != name
                || existing.schedule_expr != schedule_expr
                || existing.prompt != prompt
                || existing.enabled != enabled;
            existing.name = name;
            existing.schedule_expr = schedule_expr;
            existing.prompt = prompt;
            existing.enabled = enabled;
            if changed {
                existing.revision = existing.revision.saturating_add(1);
            }
        } else {
            st.schedules.insert(
                id.clone(),
                SimSchedule {
                    id,
                    name,
                    schedule_expr,
                    prompt,
                    enabled,
                    revision: 1,
                    last_run_id: None,
                    run_count: 0,
                },
            );
        }

        let json = schedules_json(&st);
        let resp = format!(r#"{{"ok":true,"schedules":{}}}"#, extract_array(&json));
        write_response(stream, 200, &resp);
        return;
    }

    if method == "POST" && target.starts_with(&run_prefix) && target.ends_with("/run") {
        let sched_id = &target[run_prefix.len()..target.len() - "/run".len()];
        let expected_rev = extract_json_u64(&body_str, "expected_revision");

        let current_rev = {
            let Some(sched) = st.schedules.get(sched_id) else {
                write_response(stream, 404, r#"{"error":"schedule not found"}"#);
                return;
            };
            if !st.legacy_mode
                && let Some(expected) = expected_rev
                && expected != sched.revision
            {
                let msg = format!(
                    r#"{{"error":"schedule '{sched_id}' revision mismatch: expected {expected}, current {}","revision":{}}}"#,
                    sched.revision, sched.revision
                );
                write_response(stream, 409, &msg);
                return;
            }
            sched.revision
        };

        st.next_run += 1;
        let run_id = format!("run_{}", st.next_run);
        let user_task_id = format!("ut_{}", st.next_run);
        let sched_rev_for_run = (!st.legacy_mode).then_some(current_rev);
        st.runs.insert(
            run_id.clone(),
            SimRun {
                run_id: run_id.clone(),
                user_task_id: user_task_id.clone(),
                session_id: "sess_sched".into(),
                status: "completed".into(),
                schedule_revision: sched_rev_for_run,
            },
        );
        if let Some(sched) = st.schedules.get_mut(sched_id) {
            sched.last_run_id = Some(run_id.clone());
            sched.run_count += 1;
        }
        let json = schedules_json(&st);
        let resp = format!(
            r#"{{"ok":true,"run_id":"{run_id}","user_task_id":"{user_task_id}","schedules":{}}}"#,
            extract_array(&json)
        );
        write_response(stream, 200, &resp);
        return;
    }

    if method == "POST" && target == runs_path {
        let key = idem_key.unwrap_or_default();
        if let Some(existing_id) = st.by_idempotency.get(&key).cloned()
            && let Some(run) = st.runs.get(&existing_id)
        {
            let resp = format!(
                r#"{{"run_id":"{}","user_task_id":"{}","session_id":"{}","status":"{}"}}"#,
                run.run_id, run.user_task_id, run.session_id, run.status
            );
            write_response(stream, 200, &resp);
            return;
        }
        st.next_run += 1;
        let run_id = format!("run_{}", st.next_run);
        let user_task_id = format!("ut_{}", st.next_run);
        st.runs.insert(
            run_id.clone(),
            SimRun {
                run_id: run_id.clone(),
                user_task_id: user_task_id.clone(),
                session_id: "sess_goal".into(),
                status: "completed".into(),
                schedule_revision: None,
            },
        );
        if !key.is_empty() {
            st.by_idempotency.insert(key, run_id.clone());
        }
        let resp = format!(
            r#"{{"run_id":"{run_id}","user_task_id":"{user_task_id}","session_id":"sess_goal","status":"completed"}}"#
        );
        write_response(stream, 200, &resp);
        return;
    }

    if method == "GET" && target.starts_with("/api/v1/runs/") {
        let run_id = &target["/api/v1/runs/".len()..];
        let Some(run) = st.runs.get(run_id) else {
            write_response(stream, 404, r#"{"error":"run not found"}"#);
            return;
        };
        let context = match run.schedule_revision {
            Some(rev) => format!(
                r#","context":{{"kind":"runtime","app":"schedule","attrs":{{"schedule_revision":{rev}}}}}"#
            ),
            None => String::new(),
        };
        let resp = format!(
            r#"{{"run_id":"{}","user_task_id":"{}","session_id":"{}","status":"{}"{context}}}"#,
            run.run_id, run.user_task_id, run.session_id, run.status
        );
        write_response(stream, 200, &resp);
        return;
    }

    if method == "GET" && target == "/api/v1/inbox" {
        let items: Vec<String> = st
            .inbox_items
            .iter()
            .map(|item| format!(r#"{{"id":"{}"}}"#, escape_json(item)))
            .collect();
        let resp = format!(r#"{{"items":[{}]}}"#, items.join(","));
        write_response(stream, 200, &resp);
        return;
    }

    write_response(stream, 404, r#"{"error":"route not found"}"#);
}

fn schedules_json(st: &SimState) -> String {
    let entries: Vec<String> = st
        .schedules
        .values()
        .map(|s| {
            let rev_field = if st.legacy_mode {
                String::new()
            } else {
                format!(r#","revision":{}"#, s.revision)
            };
            let last_run_field = match &s.last_run_id {
                Some(id) => format!(r#","last_run_id":"{}""#, escape_json(id)),
                None => String::new(),
            };
            format!(
                r#"{{"id":"{}","name":"{}","schedule_expr":"{}","prompt":"{}","enabled":{},"run_count":{}{rev_field}{last_run_field}}}"#,
                escape_json(&s.id),
                escape_json(&s.name),
                escape_json(&s.schedule_expr),
                escape_json(&s.prompt),
                s.enabled,
                s.run_count
            )
        })
        .collect();
    format!(r#"{{"schedules":[{}]}}"#, entries.join(","))
}

fn extract_array(schedules_envelope: &str) -> &str {
    let start = schedules_envelope.find('[').unwrap_or(0);
    let end = schedules_envelope
        .rfind(']')
        .unwrap_or(schedules_envelope.len() - 1);
    &schedules_envelope[start..=end]
}

fn escape_json(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn extract_json_string(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_json_bool(body: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\":");
    let start = body.find(&needle)? + needle.len();
    let rest = body[start..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_u64(body: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = body.find(&needle)? + needle.len();
    let rest = body[start..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn make_client(base_url: &str, token: &str) -> CueMeshHttpAuthority {
    CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(base_url, AGENT_ID, token))
        .expect("build loopback client")
}

fn sample_schedule(id: &str, prompt: &str, enabled: bool) -> ScheduleRequest {
    ScheduleRequest {
        id: id.into(),
        name: "release-watch".into(),
        schedule_expr: "0 9 * * *".into(),
        prompt: prompt.into(),
        enabled,
    }
}

#[test]
fn legacy_server_without_revision_fails_closed_for_conditional_writes() {
    let server = SimServer::start(true);
    let client = make_client(&server.base_url, VALID_TOKEN);

    // Unconditional save succeeds against legacy v0.18.0-shaped server,
    // and missing revision is preserved as None (never fabricated as 1).
    let saved = client
        .save_schedule_checked(&sample_schedule("sched_legacy", "v1", false), None)
        .expect("unconditional save on legacy server");
    assert_eq!(saved.revision, None);

    let listed = client.list_schedules().expect("list schedules");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].revision, None);

    // Conditional save against legacy server returning HTTP 200 without numeric revision
    // returns UnsupportedCapability carrying applied_id so callers know the write may
    // already have been persisted and must inspect state rather than retrying blindly.
    let err = client
        .save_schedule_checked(&sample_schedule("sched_legacy", "v2", false), Some(1))
        .expect_err("conditional save must fail closed on legacy server");
    match err {
        ServiceError::UnsupportedCapability {
            capability,
            applied_id,
            ..
        } => {
            assert_eq!(capability, "schedule.expected_revision");
            assert_eq!(applied_id.as_deref(), Some("sched_legacy"));
        }
        other => panic!("expected UnsupportedCapability, got {other:?}"),
    }

    // Conditional run-now also returns UnsupportedCapability with the started run_id
    // in applied_id so callers can inspect the run instead of triggering a duplicate.
    let err = client
        .run_schedule_now("sched_legacy", Some(1))
        .expect_err("conditional run-now must fail closed on legacy server");
    let started_run_id = match err {
        ServiceError::UnsupportedCapability {
            capability,
            applied_id,
            ..
        } => {
            assert_eq!(capability, "schedule.expected_revision");
            applied_id.expect("started run_id must be preserved in applied_id")
        }
        other => panic!("expected UnsupportedCapability, got {other:?}"),
    };
    let started = client
        .get_run(&started_run_id)
        .expect("caller can inspect started run returned in applied_id");
    assert_eq!(started.run_id, started_run_id);
    assert_eq!(started.schedule_revision, None);

    // Caller confirms the run already started instead of retrying unconditionally.
    let after_inspection = client.list_schedules().expect("list after inspection");
    assert_eq!(after_inspection[0].prompt, "v2");
    assert_eq!(after_inspection[0].run_count, Some(1));
    assert_eq!(
        after_inspection[0].last_run_id.as_deref(),
        Some(started_run_id.as_str())
    );

    // Separate unconditional manual run-now on a fresh schedule stays backward compatible.
    let fresh = client
        .save_schedule_checked(&sample_schedule("sched_uncond", "uncond", false), None)
        .expect("unconditional save on fresh schedule");
    assert_eq!(fresh.revision, None);
    let run = client
        .run_schedule_now("sched_uncond", None)
        .expect("unconditional run-now on fresh schedule");
    assert_eq!(run.revision, None);
    assert_eq!(run.run_count, Some(1));
}

#[test]
fn large_u64_revisions_round_trip_without_f64_precision_loss() {
    let server = SimServer::start(false);
    let client = make_client(&server.base_url, VALID_TOKEN);

    let above_f64 = 9_007_199_254_740_993_u64; // 2^53 + 1
    let above_i64 = 9_223_372_036_854_775_808_u64; // 2^63
    let max_u64 = u64::MAX; // 18_446_744_073_709_551_615

    server.state.lock().expect("lock").schedules.insert(
        "sched_big".into(),
        SimSchedule {
            id: "sched_big".into(),
            name: "big-rev".into(),
            schedule_expr: "0 9 * * *".into(),
            prompt: "v1".into(),
            enabled: false,
            revision: above_i64,
            last_run_id: None,
            run_count: 0,
        },
    );

    // Conflict preserves both expected (2^53 + 1) and current (2^63) exactly.
    let err = client
        .save_schedule_checked(
            &sample_schedule("sched_big", "stale", false),
            Some(above_f64),
        )
        .expect_err("stale large expected_revision must conflict");
    assert!(matches!(
        err,
        ServiceError::RevisionConflict {
            expected,
            current,
            ..
        } if expected == above_f64 && current == above_i64
    ));

    // Exact match on 2^63 succeeds without rounding through f64.
    let updated = client
        .save_schedule_checked(&sample_schedule("sched_big", "v2", false), Some(above_i64))
        .expect("exact 2^63 expected_revision should match");
    assert_eq!(updated.revision, Some(above_i64 + 1));

    // Check u64::MAX round-trip across run-now, conflict, and run receipt.
    server
        .state
        .lock()
        .expect("lock")
        .schedules
        .get_mut("sched_big")
        .expect("sched_big")
        .revision = max_u64;

    let run = client
        .run_schedule_now("sched_big", Some(max_u64))
        .expect("u64::MAX expected_revision should match");
    assert_eq!(run.revision, Some(max_u64));

    let receipt = client.get_run(&run.run_id).expect("read run receipt");
    assert_eq!(receipt.schedule_revision, Some(max_u64));

    let conflict = client
        .run_schedule_now("sched_big", Some(max_u64 - 1))
        .expect_err("u64::MAX - 1 must conflict with u64::MAX");
    assert!(matches!(
        conflict,
        ServiceError::RevisionConflict {
            expected,
            current,
            ..
        } if expected == max_u64 - 1 && current == max_u64
    ));
}

#[test]
fn two_same_owner_clients_reject_stale_edits_and_runs_and_preserve_history() {
    let server = SimServer::start(false);
    let client_a = make_client(&server.base_url, VALID_TOKEN);
    let client_b = make_client(&server.base_url, VALID_TOKEN);
    let unauthorized = make_client(&server.base_url, "invalid-token");

    // Unauthorized access returns 401.
    assert!(matches!(
        unauthorized.list_schedules(),
        Err(ServiceError::Unauthorized { .. })
    ));

    // Creating a nonexistent schedule with non-zero expected_revision conflicts.
    let err = client_a
        .save_schedule_checked(&sample_schedule("sched_goal", "bad", false), Some(1))
        .expect_err("non-zero create must conflict");
    assert!(matches!(
        err,
        ServiceError::RevisionConflict {
            expected: 1,
            current: 0,
            ..
        }
    ));

    // Client A creates disabled schedule with expected_revision 0 -> revision 1.
    let created = client_a
        .save_schedule_checked(&sample_schedule("sched_goal", "prompt-v1", false), Some(0))
        .expect("create with expected_revision 0");
    assert_eq!(created.revision, Some(1));
    assert!(!created.enabled);

    // Explicit manual run-now on disabled schedule records schedule_revision=1 without bumping revision.
    let hist_run = client_a
        .run_schedule_now("sched_goal", Some(1))
        .expect("manual run-now on disabled rev 1");
    assert_eq!(hist_run.revision, Some(1));
    assert_eq!(hist_run.run_count, Some(1));

    // Client B updates the prompt (still disabled) with fresh expected_revision 1 -> revision 2.
    let updated = client_b
        .save_schedule_checked(&sample_schedule("sched_goal", "prompt-v2", false), Some(1))
        .expect("client B update");
    assert_eq!(updated.revision, Some(2));
    assert_eq!(updated.prompt, "prompt-v2");
    assert!(!updated.enabled);

    // Client A holding stale revision 1 fails both save and run-now with 409/current=2.
    let err = client_a
        .save_schedule_checked(&sample_schedule("sched_goal", "stale", false), Some(1))
        .expect_err("stale save must conflict");
    assert!(matches!(
        err,
        ServiceError::RevisionConflict {
            expected: 1,
            current: 2,
            ..
        }
    ));
    let err = client_a
        .run_schedule_now("sched_goal", Some(1))
        .expect_err("stale run-now must conflict");
    assert!(matches!(
        err,
        ServiceError::RevisionConflict {
            expected: 1,
            current: 2,
            ..
        }
    ));

    // B's prompt is preserved and no extra run was enqueued by A's stale trigger.
    let after_conflict = client_b.list_schedules().expect("list after conflict");
    assert_eq!(after_conflict[0].prompt, "prompt-v2");
    assert_eq!(after_conflict[0].revision, Some(2));
    assert_eq!(after_conflict[0].run_count, Some(1));

    // No-op save with fresh revision 2 does not bump revision.
    let noop = client_a
        .save_schedule_checked(&sample_schedule("sched_goal", "prompt-v2", false), Some(2))
        .expect("no-op save");
    assert_eq!(noop.revision, Some(2));

    // Fresh config edit with revision 2 advances to revision 3.
    let v3 = client_a
        .save_schedule_checked(&sample_schedule("sched_goal", "prompt-v3", false), Some(2))
        .expect("fresh v3 save");
    assert_eq!(v3.revision, Some(3));

    // Historical rev-1 run receipt stays readable with schedule_revision=1 (never relabeled).
    let receipt = client_b
        .get_run(&hist_run.run_id)
        .expect("read historical run");
    assert_eq!(receipt.status.as_deref(), Some("completed"));
    assert_eq!(receipt.schedule_revision, Some(1));

    // Zero automatic dispatches occurred while disabled.
    assert_eq!(server.state.lock().expect("lock").auto_dispatches, 0);
}

#[test]
fn stale_or_incomplete_evidence_stays_quiet_and_current_evidence_deduplicates() {
    let server = SimServer::start(false);
    let authority = make_client(&server.base_url, VALID_TOKEN);
    let mut service = PersonalAgentService::new(authority);

    let current_goal = RevisionedGoal {
        goal: Goal {
            id: "goal_release".into(),
            scope: "release:watch".into(),
            active: true,
            allow_proactive: true,
        },
        revision: 2,
    };

    let complete_ev = ReleaseWatchEvidence {
        release_ref: "v0.19.0".into(),
        workflow_green: true,
        tag_present: true,
        github_wheel_verified: true,
        registry_listed: true,
    };

    // Stale revision trigger produces NoAction and zero inbox notifications.
    let stale_res = service
        .handle_revisioned_trigger(
            &current_goal,
            "sess_goal",
            &RevisionedTrigger {
                trigger: Trigger {
                    id: "trig_stale".into(),
                    goal_id: "goal_release".into(),
                    idempotency_key: "wake_stale".into(),
                    requested_scope: "release:watch".into(),
                    actionable: true,
                },
                target_revision: 1,
                evidence: Some(complete_ev.clone()),
            },
            Some("stale check"),
        )
        .expect("stale trigger");
    assert!(matches!(
        stale_res,
        TriggerResult::NoAction { outcome } if outcome.decision == Decision::NoAction
    ));

    // Incomplete evidence produces NoAction and zero inbox notifications.
    let incomplete_res = service
        .handle_revisioned_trigger(
            &current_goal,
            "sess_goal",
            &RevisionedTrigger {
                trigger: Trigger {
                    id: "trig_incomplete".into(),
                    goal_id: "goal_release".into(),
                    idempotency_key: "wake_incomplete".into(),
                    requested_scope: "release:watch".into(),
                    actionable: true,
                },
                target_revision: 2,
                evidence: Some(ReleaseWatchEvidence {
                    release_ref: "v0.19.0".into(),
                    workflow_green: true,
                    tag_present: true,
                    github_wheel_verified: false,
                    registry_listed: false,
                }),
            },
            Some("incomplete check"),
        )
        .expect("incomplete trigger");
    assert!(matches!(
        incomplete_res,
        TriggerResult::NoAction { outcome } if outcome.decision == Decision::NoAction
    ));

    // Equivalent current complete evidence with distinct wake IDs collapses to one run_id.
    let first = service
        .handle_revisioned_trigger(
            &current_goal,
            "sess_goal",
            &RevisionedTrigger {
                trigger: Trigger {
                    id: "trig_1".into(),
                    goal_id: "goal_release".into(),
                    idempotency_key: "wake_1".into(),
                    requested_scope: "release:watch".into(),
                    actionable: true,
                },
                target_revision: 2,
                evidence: Some(complete_ev.clone()),
            },
            Some("verified release"),
        )
        .expect("first complete trigger");
    let second = service
        .handle_revisioned_trigger(
            &current_goal,
            "sess_goal",
            &RevisionedTrigger {
                trigger: Trigger {
                    id: "trig_2".into(),
                    goal_id: "goal_release".into(),
                    idempotency_key: "wake_2".into(),
                    requested_scope: "release:watch".into(),
                    actionable: true,
                },
                target_revision: 2,
                evidence: Some(ReleaseWatchEvidence {
                    workflow_green: false,
                    ..complete_ev
                }),
            },
            Some("verified release replay"),
        )
        .expect("second complete trigger");

    let run_1 = match first {
        TriggerResult::Delegated { record, .. } => record.refs.task.expect("run_id"),
        other => panic!("expected Delegated, got {other:?}"),
    };
    let run_2 = match second {
        TriggerResult::Delegated { record, .. } => record.refs.task.expect("run_id"),
        other => panic!("expected Delegated, got {other:?}"),
    };
    assert_eq!(run_1, run_2);
    assert_eq!(
        service
            .authority()
            .get_inbox_summary()
            .expect("inbox")
            .item_count,
        0
    );
}
