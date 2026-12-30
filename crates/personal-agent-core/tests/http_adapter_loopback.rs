//! Protocol-simulation loopback tests for [`CueMeshHttpAuthority`].
//!
//! NOTE: These tests run against an in-process synthetic HTTP/1.1 loopback
//! server simulating the CueMesh `v0.18.0` personal/user-task contract. They
//! do NOT launch or verify an official `cuemesh-v0.18.0` binary.
#![cfg(feature = "http-adapter")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use personal_agent_core::adapters::{CliClientAdapter, PanelClientAdapter, SurfaceClient};
use personal_agent_core::http_adapter::{
    ControlReceipt, CueMeshHttpAuthority, HttpAdapterConfig, NotificationMode, ScheduleRequest,
    UserTaskHint, UserTaskIntent,
};
use personal_agent_core::policy::{Decision, Goal, Trigger};
use personal_agent_core::projection::TaskPhase;
use personal_agent_core::service::{PersonalAgentService, ServiceError, TriggerResult};

const VALID_TOKEN: &str = "loopback-fixture-token";
const AGENT_ID: &str = "assistant-fixture";

#[derive(Clone)]
struct SimRun {
    run_id: String,
    user_task_id: String,
    session_id: String,
    status: String,
    silent: bool,
}

#[derive(Clone)]
struct SimEvent {
    seq: u64,
    session_id: String,
    run_id: String,
    status: String,
    is_lifecycle: bool,
}

#[derive(Default)]
struct SimState {
    next_run: u64,
    next_task: u64,
    next_seq: u64,
    by_idempotency: BTreeMap<String, String>,
    runs: BTreeMap<String, SimRun>,
    task_status: BTreeMap<String, String>,
    events: Vec<SimEvent>,
    events_page_size: usize,
    omit_user_task_on_get_run: bool,
    steer_mode: SteerMode,
    inbox_items: Vec<String>,
    schedules: BTreeMap<String, bool>,
    steer_supported: bool,
    requests_seen: usize,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum SteerMode {
    #[default]
    Stopped,
    Refused,
    CancelRequested,
}

struct SimServer {
    base_url: String,
    state: Arc<Mutex<SimState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SimServer {
    fn start(steer_supported: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(SimState {
            steer_supported,
            ..SimState::default()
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
    let body_str = String::from_utf8_lossy(&body[..content_len.min(body.len())]).to_string();

    let (status, resp_body) = route(
        state,
        method,
        target,
        auth.as_deref(),
        idem_key.as_deref(),
        &body_str,
    );
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn json_field<'a>(body: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let start = body.find(&needle)? + needle.len();
    let rest = &body[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

fn route(
    state: &Arc<Mutex<SimState>>,
    method: &str,
    target: &str,
    auth: Option<&str>,
    idem_key: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut guard = state.lock().expect("lock state");
    guard.requests_seen += 1;

    let expected_auth = format!("Bearer {VALID_TOKEN}");
    if auth != Some(expected_auth.as_str()) {
        return (401, r#"{"error":"invalid or revoked token"}"#.into());
    }

    let path = target.split('?').next().unwrap_or(target);
    let query = target.split('?').nth(1).unwrap_or("");

    let runs_prefix = format!("/api/v1/personal/{AGENT_ID}/runs");
    if method == "POST" && path == runs_prefix {
        if let Some(key) = idem_key
            && let Some(existing_id) = guard.by_idempotency.get(key)
            && let Some(run) = guard.runs.get(existing_id)
        {
            return (
                202,
                format!(
                    r#"{{"id":"{}","run_id":"{}","user_task_id":"{}","session_id":"{}","status":"{}"}}"#,
                    run.run_id, run.run_id, run.user_task_id, run.session_id, run.status
                ),
            );
        }

        let intent = json_field(body, "intent").unwrap_or("new");
        let target_id = json_field(body, "target_id");
        let user_task_id = match intent {
            "resume" => {
                let Some(tid) = target_id else {
                    return (400, r#"{"error":"missing target_id"}"#.into());
                };
                if guard.task_status.get(tid).map(String::as_str) == Some("completed") {
                    return (
                        409,
                        r#"{"error":"cannot resume completed user task"}"#.into(),
                    );
                }
                tid.to_string()
            }
            "reopen" => {
                let Some(tid) = target_id else {
                    return (400, r#"{"error":"missing target_id"}"#.into());
                };
                tid.to_string()
            }
            _ => {
                guard.next_task += 1;
                format!("ut-{}", guard.next_task)
            }
        };

        guard.next_run += 1;
        let run_id = format!("run-{}", guard.next_run);
        let session_id = "sess-loopback".to_string();
        let silent = json_field(body, "notification") == Some("silent");
        let status = if silent { "completed" } else { "queued" }.to_string();

        let run = SimRun {
            run_id: run_id.clone(),
            user_task_id: user_task_id.clone(),
            session_id: session_id.clone(),
            status: status.clone(),
            silent,
        };
        guard.runs.insert(run_id.clone(), run);
        guard
            .task_status
            .insert(user_task_id.clone(), status.clone());
        let seq = guard.next_seq;
        guard.next_seq += 1;
        guard.events.push(SimEvent {
            seq,
            session_id: session_id.clone(),
            run_id: run_id.clone(),
            status: status.clone(),
            is_lifecycle: true,
        });
        if !silent {
            guard.inbox_items.push(run_id.clone());
        }
        if let Some(key) = idem_key {
            guard.by_idempotency.insert(key.to_string(), run_id.clone());
        }
        return (
            202,
            format!(
                r#"{{"id":"{run_id}","run_id":"{run_id}","user_task_id":"{user_task_id}","session_id":"{session_id}","status":"{status}"}}"#
            ),
        );
    }

    if method == "POST" && path.starts_with(&format!("{runs_prefix}/")) && path.ends_with("/steer")
    {
        if !guard.steer_supported {
            return (404, r#"{"error":"steer not found"}"#.into());
        }
        let run_id = path
            .trim_start_matches(&format!("{runs_prefix}/"))
            .trim_end_matches("/steer");
        let steer_mode = guard.steer_mode;
        let Some(run) = guard.runs.get_mut(run_id) else {
            return (404, r#"{"error":"run not found"}"#.into());
        };
        match steer_mode {
            SteerMode::Refused => {
                return (
                    202,
                    format!(
                        r#"{{"outcome":"refused","cancelled_previous":false,"control":{{"action":"stop","status":"refused","run_id":"{run_id}","reason":"run already terminal"}}}}"#
                    ),
                );
            }
            SteerMode::CancelRequested => {
                run.status = "cancel_requested".into();
                let ut = run.user_task_id.clone();
                let sess = run.session_id.clone();
                guard.task_status.insert(ut, "cancel_requested".into());
                let seq = guard.next_seq;
                guard.next_seq += 1;
                guard.events.push(SimEvent {
                    seq,
                    session_id: sess,
                    run_id: run_id.to_string(),
                    status: "cancel_requested".into(),
                    is_lifecycle: true,
                });
                return (
                    202,
                    format!(
                        r#"{{"outcome":"accepted","cancelled_previous":false,"control":{{"action":"stop","status":"cancel_requested","run_id":"{run_id}"}}}}"#
                    ),
                );
            }
            SteerMode::Stopped => {
                run.status = "cancelled".into();
                let ut = run.user_task_id.clone();
                let sess = run.session_id.clone();
                guard.task_status.insert(ut, "cancelled".into());
                let seq = guard.next_seq;
                guard.next_seq += 1;
                guard.events.push(SimEvent {
                    seq,
                    session_id: sess,
                    run_id: run_id.to_string(),
                    status: "cancelled".into(),
                    is_lifecycle: true,
                });
                return (
                    202,
                    format!(
                        r#"{{"outcome":"stopped","cancelled_previous":true,"control":{{"action":"stop","status":"cancelled","run_id":"{run_id}"}}}}"#
                    ),
                );
            }
        }
    }

    if method == "POST" && path.starts_with("/api/v1/runs/") && path.ends_with("/cancel") {
        let run_id = path
            .trim_start_matches("/api/v1/runs/")
            .trim_end_matches("/cancel");
        let Some(run) = guard.runs.get_mut(run_id) else {
            return (404, r#"{"error":"run not found"}"#.into());
        };
        run.status = "cancelled".into();
        let ut = run.user_task_id.clone();
        let sess = run.session_id.clone();
        guard.task_status.insert(ut.clone(), "cancelled".into());
        let seq = guard.next_seq;
        guard.next_seq += 1;
        guard.events.push(SimEvent {
            seq,
            session_id: sess,
            run_id: run_id.to_string(),
            status: "cancelled".into(),
            is_lifecycle: true,
        });
        return (
            200,
            format!(r#"{{"id":"{run_id}","user_task_id":"{ut}","status":"cancelled"}}"#),
        );
    }

    if method == "GET" && path.starts_with("/api/v1/runs/") {
        let run_id = path.trim_start_matches("/api/v1/runs/");
        let omit_ut = guard.omit_user_task_on_get_run;
        let Some(run) = guard.runs.get_mut(run_id) else {
            return (404, r#"{"error":"run not found"}"#.into());
        };
        if run.status == "queued" {
            run.status = "completed".into();
            let ut = run.user_task_id.clone();
            let sess = run.session_id.clone();
            let silent = run.silent;
            guard.task_status.insert(ut, "completed".into());
            let seq = guard.next_seq;
            guard.next_seq += 1;
            guard.events.push(SimEvent {
                seq,
                session_id: sess,
                run_id: run_id.to_string(),
                status: "completed".into(),
                is_lifecycle: true,
            });
            if silent {
                // Silent successful completion must never add an inbox item.
            }
        }
        let run = guard.runs.get(run_id).unwrap();
        if omit_ut {
            return (
                200,
                format!(
                    r#"{{"id":"{}","session_id":"{}","status":"{}"}}"#,
                    run.run_id, run.session_id, run.status
                ),
            );
        }
        return (
            200,
            format!(
                r#"{{"id":"{}","user_task_id":"{}","session_id":"{}","status":"{}"}}"#,
                run.run_id, run.user_task_id, run.session_id, run.status
            ),
        );
    }

    if method == "GET" && path.starts_with("/api/v1/user-tasks/") {
        let ut = path.trim_start_matches("/api/v1/user-tasks/");
        let Some(status) = guard.task_status.get(ut) else {
            return (404, r#"{"error":"user task not found"}"#.into());
        };
        return (
            200,
            format!(r#"{{"task":{{"id":"{ut}","status":"{status}"}}}}"#),
        );
    }

    if method == "GET" && path.starts_with("/api/v1/sessions/") && path.ends_with("/events.json") {
        let session_id = path
            .trim_start_matches("/api/v1/sessions/")
            .trim_end_matches("/events.json");
        let after: i64 = query
            .strip_prefix("after=")
            .and_then(|v| v.parse().ok())
            .unwrap_or(-1);
        let page_size = if guard.events_page_size > 0 {
            guard.events_page_size
        } else {
            128
        };
        let matching: Vec<SimEvent> = guard
            .events
            .iter()
            .filter(|ev| ev.session_id == session_id && (ev.seq as i64) > after)
            .cloned()
            .collect();
        let has_more = matching.len() > page_size;
        let page = &matching[..matching.len().min(page_size)];
        let next_after = if has_more {
            page.last().map(|ev| ev.seq as i64)
        } else {
            None
        };
        let items: Vec<String> = page
            .iter()
            .map(|ev| {
                if ev.is_lifecycle {
                    let ut = guard
                        .runs
                        .get(&ev.run_id)
                        .map(|r| r.user_task_id.as_str())
                        .unwrap_or("");
                    format!(
                        r#"{{"id":"evt-{}","seq":{},"type":"run.{}","data":{{"run_id":"{}","user_task_id":"{}","status":"{}"}}}}"#,
                        ev.seq, ev.seq, ev.status, ev.run_id, ut, ev.status
                    )
                } else {
                    format!(
                        r#"{{"id":"evt-{}","seq":{},"type":"note","data":{{"text":"heartbeat"}}}}"#,
                        ev.seq, ev.seq
                    )
                }
            })
            .collect();
        let next_field = match next_after {
            Some(next) => format!(r#","next_after":{next}"#),
            None => String::new(),
        };
        return (
            200,
            format!(r#"{{"events":[{}]{next_field}}}"#, items.join(",")),
        );
    }

    if method == "GET" && path == "/api/v1/inbox" {
        let items: Vec<String> = guard
            .inbox_items
            .iter()
            .map(|i| format!(r#""{i}""#))
            .collect();
        return (200, format!(r#"{{"items":[{}]}}"#, items.join(",")));
    }

    let sched_path = format!("/api/v1/personal/{AGENT_ID}/schedules");
    if method == "POST" && path == sched_path {
        let id = json_field(body, "id").unwrap_or("sched-1").to_string();
        let enabled = !body.contains("\"enabled\":false");
        guard.schedules.insert(id.clone(), enabled);
        return (200, format!(r#"{{"id":"{id}","enabled":{enabled}}}"#));
    }

    if method == "GET" && path == format!("/api/v1/personal/{AGENT_ID}/timeline") {
        let items: Vec<String> = guard.runs.keys().map(|id| format!(r#""{id}""#)).collect();
        return (200, format!(r#"{{"messages":[{}]}}"#, items.join(",")));
    }

    (404, r#"{"error":"route not found"}"#.into())
}

fn fixture_goal() -> Goal {
    Goal {
        id: "goal-loopback".into(),
        scope: "calendar.read".into(),
        active: true,
        allow_proactive: true,
    }
}

fn fixture_trigger(key: &str) -> Trigger {
    Trigger {
        id: "trig-1".into(),
        goal_id: "goal-loopback".into(),
        idempotency_key: key.into(),
        requested_scope: "calendar.read".into(),
        actionable: true,
    }
}

#[test]
fn rejects_non_loopback_base_urls_fail_closed() {
    let err = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        "https://example.com",
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect_err("https non-loopback rejected");
    assert!(matches!(err, ServiceError::Transport { .. }));

    let err = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        "http://example.com:8080",
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect_err("non-loopback host rejected");
    assert!(matches!(err, ServiceError::Transport { .. }));
}

#[test]
fn shared_ids_across_cli_and_panel_clients_over_loopback() {
    let server = SimServer::start(true);
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("valid loopback adapter");
    let mut service = PersonalAgentService::new(authority);
    let mut cli = CliClientAdapter::new();
    let mut panel = PanelClientAdapter::new();

    let delegated = service
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("k-share-1"),
            "Prepare the morning brief for today",
            None,
            None,
            None,
            None,
        )
        .expect("delegation succeeds");
    let task_id = match delegated {
        TriggerResult::Delegated { outcome, record } => {
            assert_eq!(outcome.decision, Decision::ProposeDelegation);
            record.refs.task.expect("upstream run id")
        }
        other => panic!("expected delegation, got {other:?}"),
    };

    let verified = service.verify(&task_id).expect("verify succeeds");
    assert_eq!(verified.phase, TaskPhase::Verified);
    assert_eq!(verified.refs.receipt.as_deref(), Some("ut-1"));

    assert_eq!(cli.reconnect(&service, "sess-loopback").unwrap(), 2);
    assert_eq!(panel.reconnect(&service, "sess-loopback").unwrap(), 2);
    let cli_view = cli.current_projection().unwrap();
    let panel_view = panel.current_projection().unwrap();
    assert!(cli_view.shares_identities_with(panel_view));
    assert_eq!(cli_view.refs.task.as_deref(), Some("run-1"));
    assert_eq!(cli_view.refs.receipt.as_deref(), Some("ut-1"));
    assert_eq!(cli_view.phase, TaskPhase::Verified);
    assert_eq!(service.authority().get_timeline_count().unwrap(), 1);
}

#[test]
fn revoked_token_is_rejected_with_unauthorized() {
    let server = SimServer::start(true);
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        "revoked-token",
    ))
    .expect("adapter created");
    let mut service = PersonalAgentService::new(authority);

    let err = service
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("k-revoked"),
            "Prepare the morning brief",
            None,
            None,
            None,
            None,
        )
        .expect_err("revoked token rejected");
    assert!(matches!(err, ServiceError::Unauthorized { .. }));
    assert!(server.state.lock().unwrap().runs.is_empty());
}

#[test]
fn idempotent_replay_and_resume_conflict_vs_reopen() {
    let server = SimServer::start(true);
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter created");

    let hint = UserTaskHint {
        intent: UserTaskIntent::New,
        alias: Some("A".into()),
        target_id: None,
        summary: Some("handoff".into()),
    };
    let first = authority
        .submit_personal_run("initial", "idem-1", None, Some(&hint))
        .expect("first submit");
    let replay = authority
        .submit_personal_run("initial", "idem-1", None, Some(&hint))
        .expect("replay submit");
    assert_eq!(first.run_id, replay.run_id);
    assert_eq!(first.user_task_id, replay.user_task_id);
    assert_eq!(server.state.lock().unwrap().runs.len(), 1);

    let completed = authority.get_run(&first.run_id).expect("read completed");
    assert_eq!(completed.status.as_deref(), Some("completed"));
    let ut = first.user_task_id.expect("user_task_id");
    assert_eq!(
        authority.get_user_task_status(&ut).unwrap().as_deref(),
        Some("completed")
    );

    let resume_err = authority
        .submit_personal_run(
            "follow up",
            "idem-resume",
            None,
            Some(&UserTaskHint {
                intent: UserTaskIntent::Resume,
                alias: None,
                target_id: Some(ut.clone()),
                summary: None,
            }),
        )
        .expect_err("resume on completed task must conflict");
    assert!(matches!(resume_err, ServiceError::Conflict { .. }));

    let reopened = authority
        .submit_personal_run(
            "follow up",
            "idem-reopen",
            None,
            Some(&UserTaskHint {
                intent: UserTaskIntent::Reopen,
                alias: None,
                target_id: Some(ut.clone()),
                summary: None,
            }),
        )
        .expect("reopen succeeds");
    assert_ne!(reopened.run_id, first.run_id);
    assert_eq!(reopened.user_task_id.as_deref(), Some(ut.as_str()));
}

#[test]
fn steer_stop_receipt_and_cancel_fallback() {
    let server = SimServer::start(true);
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter created");
    let run = authority
        .submit_personal_run("long task", "idem-stop", None, None)
        .expect("submit");
    let receipt = authority
        .steer_stop(&run.run_id, Some("idem-steer-1"))
        .expect("steer stop");
    assert_eq!(receipt.outcome.as_deref(), Some("stopped"));
    assert_eq!(receipt.cancelled_previous, Some(true));
    assert_eq!(
        receipt.control,
        Some(ControlReceipt {
            action: Some("stop".into()),
            status: Some("cancelled".into()),
            run_id: Some(run.run_id.clone()),
            reason: None,
        })
    );

    // Fallback when steer endpoint returns 404.
    let fallback_server = SimServer::start(false);
    let fallback_auth = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &fallback_server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("fallback adapter");
    let mut service = PersonalAgentService::new(fallback_auth);
    let delegated = service
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("idem-fb"),
            "Run fallback cancellation check",
            None,
            None,
            None,
            None,
        )
        .expect("delegation");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => record.refs.task.unwrap(),
        other => panic!("expected delegation, got {other:?}"),
    };
    let cancelled = service.cancel(&task_id).expect("cancel fallback");
    assert_eq!(cancelled.phase, TaskPhase::Cancelled);
}

#[test]
fn silent_notification_quiet_policy_and_disabled_schedule() {
    let server = SimServer::start(true);
    let mut config = HttpAdapterConfig::loopback(&server.base_url, AGENT_ID, VALID_TOKEN);
    config.notification = NotificationMode::Silent;
    let authority = CueMeshHttpAuthority::new(config).expect("adapter created");
    let mut service = PersonalAgentService::new(authority);

    let before_reqs = server.state.lock().unwrap().requests_seen;
    let mut quiet_trigger = fixture_trigger("idem-quiet");
    quiet_trigger.actionable = false;
    let quiet = service
        .handle_trigger(&fixture_goal(), "sess-loopback", &quiet_trigger)
        .expect("quiet outcome");
    assert!(matches!(quiet, TriggerResult::NoAction { .. }));
    assert_eq!(server.state.lock().unwrap().requests_seen, before_reqs);

    let before_inbox = service.authority().get_inbox_summary().unwrap().item_count;
    let silent = service
        .authority()
        .submit_personal_run(
            "silent check",
            "idem-silent",
            Some(NotificationMode::Silent),
            None,
        )
        .expect("silent run");
    assert_eq!(silent.status.as_deref(), Some("completed"));
    let after_inbox = service.authority().get_inbox_summary().unwrap().item_count;
    assert_eq!(after_inbox, before_inbox);

    let saved_enabled = service
        .authority()
        .save_schedule(&ScheduleRequest {
            id: "paused-check".into(),
            name: "Paused Schedule".into(),
            schedule_expr: "* * * * *".into(),
            prompt: "must not run".into(),
            enabled: false,
        })
        .expect("save disabled schedule");
    assert!(!saved_enabled);
    assert_eq!(
        server.state.lock().unwrap().schedules.get("paused-check"),
        Some(&false)
    );
}

#[test]
fn debug_redacts_bearer_token_and_rejects_control_characters() {
    let secret = "super-secret-token-value";
    let config = HttpAdapterConfig::loopback("http://127.0.0.1:9999", AGENT_ID, secret);
    assert!(!format!("{config:?}").contains(secret));

    let mut authority = CueMeshHttpAuthority::new(config).expect("valid config");
    assert!(!format!("{authority:?}").contains(secret));
    let service = PersonalAgentService::new(authority.clone());
    assert!(!format!("{service:?}").contains(secret));

    assert!(
        authority
            .set_bearer_token("bad\r\nX-Injected: yes")
            .is_err()
    );
    assert!(
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
            "http://127.0.0.1:9999/api\r\nX-Bad: 1",
            AGENT_ID,
            VALID_TOKEN,
        ))
        .is_err()
    );
    assert!(
        authority
            .submit_personal_run("hello", "k\r\nX-Injected: yes", None, None)
            .is_err()
    );
}

#[test]
fn steer_refused_and_cancel_requested_are_not_terminal_cancelled() {
    let refused_server = SimServer::start(true);
    refused_server.state.lock().unwrap().steer_mode = SteerMode::Refused;
    let refused_auth = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &refused_server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let mut refused_svc = PersonalAgentService::new(refused_auth);
    let delegated = refused_svc
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("idem-ref"),
            "Run refused cancel check",
            None,
            None,
            None,
            None,
        )
        .expect("delegate");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => record.refs.task.unwrap(),
        other => panic!("expected delegation, got {other:?}"),
    };
    let err = refused_svc
        .cancel(&task_id)
        .expect_err("refused must not succeed as cancelled");
    assert!(matches!(err, ServiceError::Conflict { .. }));

    let pending_server = SimServer::start(true);
    pending_server.state.lock().unwrap().steer_mode = SteerMode::CancelRequested;
    let pending_auth = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &pending_server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let mut pending_svc = PersonalAgentService::new(pending_auth);
    let delegated = pending_svc
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("idem-pend"),
            "Run pending cancel check",
            None,
            None,
            None,
            None,
        )
        .expect("delegate");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => record.refs.task.unwrap(),
        other => panic!("expected delegation, got {other:?}"),
    };
    let record = pending_svc.cancel(&task_id).expect("pending cancel");
    assert_eq!(record.phase, TaskPhase::Delegated);
}

#[test]
fn verify_preserves_receipt_when_run_response_omits_user_task_id() {
    let server = SimServer::start(true);
    server.state.lock().unwrap().omit_user_task_on_get_run = true;
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let mut service = PersonalAgentService::new(authority);

    let delegated = service
        .handle_goal_trigger(
            &fixture_goal(),
            "sess-loopback",
            &fixture_trigger("idem-keep-ut"),
            "Verify user_task_id retention",
            None,
            None,
            None,
            None,
        )
        .expect("delegate");
    let task_id = match delegated {
        TriggerResult::Delegated { record, .. } => {
            assert_eq!(record.refs.receipt.as_deref(), Some("ut-1"));
            record.refs.task.unwrap()
        }
        other => panic!("expected delegation, got {other:?}"),
    };

    let verified = service.verify(&task_id).expect("verify");
    assert_eq!(verified.phase, TaskPhase::Verified);
    assert_eq!(verified.refs.receipt.as_deref(), Some("ut-1"));
}

#[test]
fn session_events_follow_next_after_and_include_seq_zero() {
    let server = SimServer::start(true);
    {
        let mut st = server.state.lock().unwrap();
        st.events_page_size = 1;
        st.events.push(SimEvent {
            seq: 0,
            session_id: "sess-paged".into(),
            run_id: "run-p1".into(),
            status: "queued".into(),
            is_lifecycle: true,
        });
        st.events.push(SimEvent {
            seq: 1,
            session_id: "sess-paged".into(),
            run_id: String::new(),
            status: String::new(),
            is_lifecycle: false,
        });
        st.events.push(SimEvent {
            seq: 2,
            session_id: "sess-paged".into(),
            run_id: "run-p1".into(),
            status: "completed".into(),
            is_lifecycle: true,
        });
    }

    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let service = PersonalAgentService::new(authority);
    let snap = service.sync_session("sess-paged").expect("snapshot");
    assert_eq!(snap.latest_seq, 2);
    assert_eq!(snap.records.len(), 2);
    assert_eq!(snap.records[0].seq, 0);
    assert_eq!(snap.records[0].refs.task.as_deref(), Some("run-p1"));
    assert_eq!(snap.records[1].seq, 2);
    assert_eq!(snap.records[1].phase, TaskPhase::Verified);

    let mut cli = CliClientAdapter::new();
    assert_eq!(cli.reconnect(&service, "sess-paged").unwrap(), 2);
    assert_eq!(cli.last_seq(), 2);
    assert_eq!(cli.current_projection().unwrap().phase, TaskPhase::Verified);
}

fn spawn_raw_response(raw: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind raw server");
    let addr = listener.local_addr().expect("local addr");
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(raw);
            let _ = stream.flush();
        }
    });
    format!("http://{addr}")
}

#[test]
fn plain_text_error_status_and_malformed_wire_responses() {
    let url_401 = spawn_raw_response(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\nbad token",
    );
    let auth_401 =
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(&url_401, AGENT_ID, VALID_TOKEN))
            .unwrap();
    assert!(matches!(
        auth_401.get_run("r1"),
        Err(ServiceError::Unauthorized { .. })
    ));

    let url_404 = spawn_raw_response(
        b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\n\r\nnot found",
    );
    let auth_404 =
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(&url_404, AGENT_ID, VALID_TOKEN))
            .unwrap();
    assert!(matches!(
        auth_404.get_run("r1"),
        Err(ServiceError::TaskNotFound { .. })
    ));

    let url_trunc = spawn_raw_response(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{}");
    let auth_trunc = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &url_trunc,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .unwrap();
    assert!(matches!(
        auth_trunc.get_run("r1"),
        Err(ServiceError::Transport { .. })
    ));

    let url_bad_chunk = spawn_raw_response(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}XX0\r\n\r\n",
    );
    let auth_bad_chunk = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &url_bad_chunk,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .unwrap();
    assert!(matches!(
        auth_bad_chunk.get_run("r1"),
        Err(ServiceError::Transport { .. })
    ));

    let url_no_final_crlf =
        spawn_raw_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n");
    let auth_no_final_crlf = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &url_no_final_crlf,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .unwrap();
    assert!(matches!(
        auth_no_final_crlf.get_run("r1"),
        Err(ServiceError::Transport { .. })
    ));

    let url_overflow_chunk = spawn_raw_response(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nab\r\n0\r\n\r\n",
    );
    let auth_overflow_chunk = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &url_overflow_chunk,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .unwrap();
    assert!(matches!(
        auth_overflow_chunk.get_run("r1"),
        Err(ServiceError::Transport { .. })
    ));

    let mut deep = "[".repeat(128);
    deep.push_str(&"]".repeat(128));
    let raw_deep = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{deep}",
        deep.len()
    );
    let url_deep = spawn_raw_response(Box::leak(raw_deep.into_boxed_str()).as_bytes());
    let auth_deep = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &url_deep,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .unwrap();
    assert!(matches!(
        auth_deep.get_run("r1"),
        Err(ServiceError::Transport { .. })
    ));
}

#[test]
fn verify_result_resolves_user_task_id_from_upstream_response() {
    let server = SimServer::start(true);
    let authority = CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
        &server.base_url,
        AGENT_ID,
        VALID_TOKEN,
    ))
    .expect("adapter");
    let receipt = authority
        .submit_personal_run("Direct personal run", "idem-direct-ut", None, None)
        .expect("submit");
    let mut service = PersonalAgentService::new(authority);
    let verified = service.verify(&receipt.run_id).expect("verify");
    assert_eq!(verified.phase, TaskPhase::Verified);
    assert_eq!(verified.refs.receipt.as_deref(), Some("ut-1"));
    assert_eq!(verified.user_task_id.as_deref(), Some("ut-1"));
}
