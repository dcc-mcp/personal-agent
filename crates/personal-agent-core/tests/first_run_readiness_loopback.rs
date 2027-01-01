//! Isolated first-run readiness loopback fixtures for the CueMesh `v0.20.0`
//! `GET /api/v1/runtimes` contract.
//!
//! All fixtures are synthetic in-process HTTP/1.1 servers. They do not launch
//! a provider runtime, contact an account, install software, or send a model
//! prompt. Every reported state is a simulation of upstream-reported fields,
//! never a claim of actual local provider readiness.
#![cfg(feature = "http-adapter")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use personal_agent_core::CUEMESH_READINESS_TARGET_VERSION;
use personal_agent_core::http_adapter::{CueMeshHttpAuthority, HttpAdapterConfig};
use personal_agent_core::readiness::{DiscoveryState, ReadinessState};
use personal_agent_core::service::ServiceError;

const TOKEN: &str = "readiness-fixture-token";

#[derive(Clone, Default)]
struct Snapshot {
    body: String,
    status: u16,
    refresh_requests: usize,
    total_requests: usize,
}

struct FixtureServer {
    base_url: String,
    snapshot: Arc<Mutex<Snapshot>>,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start(initial: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let snapshot = Arc::new(Mutex::new(Snapshot {
            body: initial.to_string(),
            status: 200,
            refresh_requests: 0,
            total_requests: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let server_snapshot = Arc::clone(&snapshot);
        let server_stop = Arc::clone(&stop);
        let server_active = Arc::clone(&active);

        let handle = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        server_active.fetch_add(1, Ordering::Relaxed);
                        serve_conn(&mut stream, &server_snapshot);
                        server_active.fetch_sub(1, Ordering::Relaxed);
                    }
                    Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            snapshot,
            stop,
            active,
            handle: Some(handle),
        }
    }

    fn set_snapshot(&self, body: &str) {
        let mut guard = self.snapshot.lock().expect("lock");
        guard.body = body.to_string();
        guard.status = 200;
    }

    fn set_status(&self, status: u16, body: &str) {
        let mut guard = self.snapshot.lock().expect("lock");
        guard.status = status;
        guard.body = body.to_string();
    }

    fn requests(&self) -> (usize, usize) {
        let guard = self.snapshot.lock().expect("lock");
        (guard.total_requests, guard.refresh_requests)
    }

    fn authority(&self) -> CueMeshHttpAuthority {
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
            &self.base_url,
            "personal-agent-fixture",
            TOKEN,
        ))
        .expect("authority")
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_conn(stream: &mut TcpStream, snapshot: &Arc<Mutex<Snapshot>>) {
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
    let auth = lines.find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("authorization")
            .then(|| v.trim().to_string())
    });

    let (status, body) = {
        let mut guard = snapshot.lock().expect("lock");
        guard.total_requests += 1;
        if target.contains("refresh=true") {
            guard.refresh_requests += 1;
        }
        if auth.as_deref() != Some(&format!("Bearer {TOKEN}")) {
            (401, r#"{"error":"unauthorized"}"#.to_string())
        } else if method != "GET" || !target.starts_with("/api/v1/runtimes") {
            (404, r#"{"error":"not_found"}"#.to_string())
        } else {
            (guard.status, guard.body.clone())
        }
    };
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn snapshot(
    runtimes: &str,
    local: &str,
    installed_commands: &str,
    discovery_pending: bool,
    default_agent_id: &str,
) -> String {
    format!(
        r#"{{"runtimes":{runtimes},"installed_commands":{installed_commands},"execution_host":"service","discovery_pending":{discovery_pending},"recommendation_pending":false,"local_discovery":{{"runtimes":{local}}},"default_agent_id":{default_agent_id}}}"#
    )
}

fn entrypoint(available: bool, controls: &str) -> String {
    format!(
        r#"{{"transport":"command","protocol":"acp","configured":true,"available":{available},"controls":{controls}}}"#
    )
}

#[test]
fn none_single_and_multiple_ready_providers() {
    assert_eq!(CUEMESH_READINESS_TARGET_VERSION, "0.20.0");
    let server = FixtureServer::start(&snapshot("[]", "[]", "[]", false, "null"));
    let authority = server.authority();

    let none = authority.first_run_readiness(false).expect("none");
    assert_eq!(none.state, ReadinessState::NoRuntime);
    assert_eq!(none.discovery, DiscoveryState::Settled);
    assert_eq!(none.execution_host.as_deref(), Some("service"));
    assert_eq!(none.default_agent_id, None);
    assert!(none.entrypoints.is_empty());

    let single = snapshot(
        r#"[{"agent_id":"opencode","entrypoints":{"acp":{"transport":"command","protocol":"acp","configured":true,"available":true,"controls":{"model":"session_options","effort":"session_options"}}}}]"#,
        r#"[{"id":"opencode","name":"OpenCode","installed":true,"availability":"available"}]"#,
        r#"[{"id":"opencode","name":"OpenCode","command":"opencode"}]"#,
        false,
        r#""opencode""#,
    );
    server.set_snapshot(&single);
    let one = authority.first_run_readiness(false).expect("one");
    assert_eq!(one.state, ReadinessState::Ready);
    assert_eq!(one.default_agent_id.as_deref(), Some("opencode"));
    assert_eq!(one.entrypoints.len(), 1);
    assert!(one.entrypoints[0].controls.contains("model"));
    assert_eq!(one.installed_commands, vec!["opencode".to_string()]);

    let multiple = snapshot(
        r#"[
            {"agent_id":"claude-code","entrypoints":{"acp":{"transport":"command","protocol":"acp","configured":true,"available":true,"controls":{"model":"run_options"}}}},
            {"agent_id":"codex","entrypoints":{"acp":{"transport":"command","protocol":"codex-app-server","configured":true,"available":true,"controls":{"model":"session_options"}}}},
            {"agent_id":"cursor","entrypoints":{"acp":{"transport":"command","protocol":"acp","configured":true,"available":false,"controls":null}}}
        ]"#,
        r#"[
            {"id":"claude-code","name":"Claude Code","installed":true,"availability":"available"},
            {"id":"codex","name":"Codex","installed":true,"availability":"available"},
            {"id":"cursor","name":"Cursor","installed":true,"availability":"needs_login"}
        ]"#,
        "[]",
        false,
        r#""claude-code""#,
    );
    server.set_snapshot(&multiple);
    let many = authority.first_run_readiness(false).expect("many");
    assert_eq!(many.state, ReadinessState::Ready);
    assert_eq!(many.entrypoints.len(), 3);
    assert_eq!(many.local_runtimes.len(), 3);
    assert_eq!(
        many.local_runtimes[2].availability.as_deref(),
        Some("needs_login")
    );
    let json = many.to_json();
    assert!(json.contains("\"state\":\"ready\""));
    assert!(json.contains("\"needs_login\""));
    assert!(!json.contains(TOKEN));
}

#[test]
fn desktop_installed_without_path_and_missing_setup() {
    let setup = snapshot(
        &format!(
            r#"[{{"agent_id":"codex","entrypoints":{{"acp":{}}}}}]"#,
            entrypoint(false, "null")
        ),
        r#"[
            {"id":"codex","name":"Codex","installed":true,"availability":"needs_configuration"},
            {"id":"cursor","name":"Cursor","installed":true,"availability":"needs_login"},
            {"id":"gemini-cli","name":"Gemini CLI","installed":true,"availability":"needs_verification"}
        ]"#,
        r#"[{"id":"codex","name":"Codex","command":"codex"}]"#,
        false,
        "null",
    );
    let server = FixtureServer::start(&setup);
    let readiness = server
        .authority()
        .first_run_readiness(false)
        .expect("setup");
    assert_eq!(readiness.state, ReadinessState::SetupNeeded);
    assert_eq!(readiness.discovery, DiscoveryState::Settled);
    let availability: Vec<_> = readiness
        .local_runtimes
        .iter()
        .map(|item| item.availability.as_deref())
        .collect();
    assert_eq!(
        availability,
        vec![
            Some("needs_configuration"),
            Some("needs_login"),
            Some("needs_verification")
        ]
    );
    assert_eq!(readiness.installed_commands, vec!["codex".to_string()]);
}

#[test]
fn pending_checking_refresh_and_restart_readback() {
    let checking = snapshot(
        &format!(
            r#"[{{"agent_id":"opencode","entrypoints":{{"acp":{}}}}}]"#,
            entrypoint(false, "null")
        ),
        r#"[{"id":"opencode","name":"OpenCode","installed":true,"availability":"checking","last_availability":"available"}]"#,
        "[]",
        true,
        "null",
    );
    let server = FixtureServer::start(&checking);
    let authority = server.authority();
    let pending = authority.first_run_readiness(false).expect("pending");
    assert_eq!(pending.state, ReadinessState::Checking);
    assert_eq!(pending.discovery, DiscoveryState::Pending);
    assert!(!pending.entrypoints[0].available);

    let refreshed = authority.first_run_readiness(true).expect("refresh");
    assert_eq!(refreshed.state, ReadinessState::Checking);
    assert_eq!(server.requests().1, 1);

    // Simulate service restart: a fresh authority reads the settled snapshot.
    let settled = snapshot(
        &format!(
            r#"[{{"agent_id":"opencode","entrypoints":{{"acp":{}}}}}]"#,
            entrypoint(true, r#"{"model":"session_options"}"#)
        ),
        r#"[{"id":"opencode","name":"OpenCode","installed":true,"availability":"available"}]"#,
        "[]",
        false,
        r#""opencode""#,
    );
    server.set_snapshot(&settled);
    let restarted_authority = server.authority();
    let after_restart = restarted_authority
        .first_run_readiness(false)
        .expect("restart readback");
    assert_eq!(after_restart.state, ReadinessState::Ready);
    assert_eq!(after_restart.discovery, DiscoveryState::Settled);
    assert_eq!(after_restart.default_agent_id.as_deref(), Some("opencode"));
    assert_eq!(server.requests().0, 3);
}

#[test]
fn offline_revoked_and_unauthorized_fail_closed() {
    let revoked = snapshot(
        &format!(
            r#"[{{"agent_id":"cursor","entrypoints":{{"acp":{}}}}}]"#,
            entrypoint(false, "null")
        ),
        r#"[
            {"id":"cursor","name":"Cursor","installed":true,"availability":"unavailable"},
            {"id":"opencode","name":"OpenCode","installed":false,"availability":"missing"}
        ]"#,
        "[]",
        false,
        "null",
    );
    let server = FixtureServer::start(&revoked);
    let readiness = server
        .authority()
        .first_run_readiness(false)
        .expect("revoked");
    assert_eq!(readiness.state, ReadinessState::SetupNeeded);
    assert_eq!(
        readiness.local_runtimes[0].availability.as_deref(),
        Some("unavailable")
    );
    assert_eq!(
        readiness.local_runtimes[1].availability.as_deref(),
        Some("missing")
    );

    server.set_status(401, r#"{"error":"unauthorized"}"#);
    let err = server
        .authority()
        .first_run_readiness(false)
        .expect_err("revoked token must fail closed");
    assert!(matches!(err, ServiceError::Unauthorized { .. }));

    server.set_status(200, r#"{"execution_host":"service","runtimes":[]}"#);
    let legacy = server
        .authority()
        .first_run_readiness(false)
        .expect("legacy");
    assert_eq!(legacy.state, ReadinessState::UnsupportedSnapshot);
    assert_eq!(legacy.discovery, DiscoveryState::Unknown);

    server.set_status(200, "{invalid");
    assert!(matches!(
        server.authority().first_run_readiness(false),
        Err(ServiceError::Transport { .. })
    ));
    assert_eq!(server.active.load(Ordering::Relaxed), 0);
}
