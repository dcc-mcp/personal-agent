//! Isolated loopback fixtures for provider-neutral CueMesh runtime discovery,
//! unified model catalog (`GET /api/v1/models/catalog`), agent run-options
//! (`GET /api/v1/agents/{id}/run-options`), graceful HTTP 404 fallback, and
//! strict upstream-only `RuntimeSelection` validation/normalization.
//!
//! All fixtures are synthetic in-process HTTP/1.1 servers. They never launch a
//! runtime, contact an account, or embed hardcoded vendor model lists.
#![cfg(feature = "http-adapter")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use personal_agent_core::http_adapter::{CueMeshHttpAuthority, HttpAdapterConfig};
use personal_agent_core::readiness::{
    DiscoveryState, ReadinessState, RuntimeSelection, RuntimeSelectionError,
    normalize_runtime_selection,
};
use personal_agent_core::service::ServiceError;

const TOKEN: &str = "catalog-fixture-token";

#[derive(Clone, Default)]
struct FixtureState {
    routes: BTreeMap<String, (u16, String)>,
    seen_targets: Vec<String>,
}

struct CatalogFixtureServer {
    base_url: String,
    state: Arc<Mutex<FixtureState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl CatalogFixtureServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(Mutex::new(FixtureState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let srv_state = Arc::clone(&state);
        let srv_stop = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !srv_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        serve(&mut stream, &srv_state);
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
            state,
            stop,
            handle: Some(handle),
        }
    }

    fn set_route(&self, path: &str, status: u16, body: &str) {
        let mut guard = self.state.lock().expect("lock");
        guard
            .routes
            .insert(path.to_string(), (status, body.to_string()));
    }

    fn seen_targets(&self) -> Vec<String> {
        self.state.lock().expect("lock").seen_targets.clone()
    }

    fn authority(&self) -> CueMeshHttpAuthority {
        CueMeshHttpAuthority::new(HttpAdapterConfig::loopback(
            &self.base_url,
            "runtime-alpha",
            TOKEN,
        ))
        .expect("authority")
    }
}

impl Drop for CatalogFixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(stream: &mut TcpStream, state: &Arc<Mutex<FixtureState>>) {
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
        let mut guard = state.lock().expect("lock");
        guard.seen_targets.push(target.to_string());
        if auth.as_deref() != Some(&format!("Bearer {TOKEN}")) {
            (401, r#"{"error":"unauthorized"}"#.to_string())
        } else if method != "GET" {
            (405, r#"{"error":"method_not_allowed"}"#.to_string())
        } else if let Some(entry) = guard.routes.get(target) {
            entry.clone()
        } else {
            (404, r#"{"error":"not_found"}"#.to_string())
        }
    };

    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[test]
fn discovers_runtimes_catalog_and_run_options_with_zero_hardcoding() {
    let server = CatalogFixtureServer::start();
    server.set_route(
        "/api/v1/runtimes",
        200,
        r#"{
            "execution_host": "service",
            "discovery_pending": false,
            "recommendation_pending": false,
            "default_agent_id": "runtime-alpha",
            "installed_commands": [{"id": "runtime-alpha"}],
            "local_discovery": {
                "runtimes": [
                    {"id": "runtime-alpha", "name": "Runtime Alpha", "installed": true, "availability": "available"},
                    {"id": "runtime-beta", "name": "Runtime Beta", "installed": true, "availability": "needs_login"}
                ]
            },
            "runtimes": [
                {"agent_id": "runtime-alpha", "entrypoints": {"acp": {"transport": "command", "configured": true, "available": true, "controls": {"model": "run_options"}}}},
                {"agent_id": "runtime-beta", "entrypoints": {"acp": {"transport": "command", "configured": true, "available": false, "controls": null}}}
            ]
        }"#,
    );
    server.set_route(
        "/api/v1/models/catalog",
        200,
        r#"{
            "agents": [
                {
                    "agent": "runtime-alpha",
                    "default_model": "model-primary",
                    "models": [
                        {
                            "value": "model-primary",
                            "label": "Primary Model",
                            "provider": "fixture-provider",
                            "source": "run_options",
                            "vision": true,
                            "default": true,
                            "efforts": [
                                {"value": "low", "label": "Low"},
                                {"value": "medium", "label": "Medium"}
                            ],
                            "default_effort": "medium"
                        },
                        {
                            "value": "model-reasoning",
                            "label": "Reasoning Model",
                            "provider": "fixture-provider",
                            "source": "host_config",
                            "vision": false,
                            "default": false
                        }
                    ],
                    "efforts": [
                        {"value": "low", "label": "Low"},
                        {"value": "high", "label": "High"}
                    ],
                    "tiers": ["standard"],
                    "sources": ["run_options", "host_config"],
                    "generated_at": "2027-01-02T00:00:00Z"
                }
            ],
            "generated_at": "2027-01-02T00:00:00Z"
        }"#,
    );
    server.set_route(
        "/api/v1/models/catalog?agent=runtime-alpha&refresh=true",
        200,
        r#"{
            "agent": "runtime-alpha",
            "default_model": "model-primary",
            "models": [{"value": "model-primary", "label": "Primary Model", "vision": true, "default": true}],
            "efforts": ["low", "medium"],
            "tiers": ["standard"],
            "sources": ["run_options"]
        }"#,
    );
    server.set_route(
        "/api/v1/agents/runtime-alpha/run-options",
        200,
        r#"{
            "models": ["model-primary", "model-fast"],
            "model_labels": {"model-fast": "Fast Tier Model"},
            "efforts": ["low", "medium", "high"],
            "tiers": ["standard", "priority"],
            "fast_models": ["model-fast"]
        }"#,
    );

    let authority = server.authority();
    let readiness = authority.first_run_readiness(false).expect("readiness");
    assert_eq!(readiness.state, ReadinessState::Ready);
    assert_eq!(readiness.discovery, DiscoveryState::Settled);
    assert_eq!(readiness.available_agent_ids(), vec!["runtime-alpha"]);
    assert!(readiness.is_agent_available("runtime-alpha"));
    assert!(!readiness.is_agent_available("runtime-beta"));

    let catalog = authority
        .model_catalog(None, false)
        .expect("catalog")
        .expect("catalog present");
    assert_eq!(catalog.runtimes.len(), 1);
    let alpha = catalog.runtime("runtime-alpha").expect("runtime-alpha");
    assert_eq!(alpha.models.len(), 2);

    let refreshed = authority
        .model_catalog(Some("runtime-alpha"), true)
        .expect("agent catalog")
        .expect("present");
    assert_eq!(refreshed.runtimes[0].agent_id, "runtime-alpha");

    let run_options = authority
        .agent_run_options("runtime-alpha")
        .expect("run options")
        .expect("present");
    assert_eq!(run_options.models.len(), 2);
    assert_eq!(run_options.models[1].label, "Fast Tier Model");

    // Validate & normalize strictly against discovered upstream snapshots.
    let resolved = normalize_runtime_selection(
        &RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: None,
            effort: None,
            tier: Some("PRIORITY".into()),
        },
        Some(&readiness),
        Some(&catalog),
        Some(&run_options),
    )
    .expect("normalized default selection");
    assert_eq!(resolved.model.as_deref(), Some("model-primary"));
    assert_eq!(resolved.effort.as_deref(), Some("medium"));
    assert_eq!(resolved.tier.as_deref(), Some("priority"));

    // Model advertised only by run-options is accepted when run_options is supplied.
    let fast_choice = normalize_runtime_selection(
        &RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: Some("model-fast".into()),
            effort: Some("HIGH".into()),
            tier: Some("standard".into()),
        },
        Some(&readiness),
        Some(&catalog),
        Some(&run_options),
    )
    .expect("run-options model");
    assert_eq!(fast_choice.model.as_deref(), Some("model-fast"));
    assert_eq!(fast_choice.effort.as_deref(), Some("high"));

    // Arbitrary unoffered model fails closed.
    let rejected = normalize_runtime_selection(
        &RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: Some("fabricated-model".into()),
            effort: None,
            tier: None,
        },
        Some(&readiness),
        Some(&catalog),
        Some(&run_options),
    );
    assert!(matches!(
        rejected,
        Err(RuntimeSelectionError::ModelNotOffered { .. })
    ));

    let seen = server.seen_targets();
    assert!(seen.contains(&"/api/v1/models/catalog?agent=runtime-alpha&refresh=true".to_string()));
    assert!(seen.contains(&"/api/v1/agents/runtime-alpha/run-options".to_string()));
}

#[test]
fn older_cuemesh_404_returns_none_while_errors_and_bad_schemas_fail_closed() {
    let server = CatalogFixtureServer::start();
    server.set_route(
        "/api/v1/runtimes",
        200,
        r#"{
            "execution_host": "service",
            "discovery_pending": false,
            "local_discovery": {"runtimes": [{"id": "runtime-alpha", "installed": true, "availability": "available"}]},
            "runtimes": [{"agent_id": "runtime-alpha", "entrypoints": {"acp": {"available": true, "configured": true}}}]
        }"#,
    );

    let authority = server.authority();
    let readiness = authority.first_run_readiness(false).expect("readiness");

    // Older CueMesh returns HTTP 404 for /models/catalog and /agents/{id}/run-options.
    assert_eq!(authority.model_catalog(None, false).expect("404 ok"), None);
    assert_eq!(
        authority
            .agent_run_options("runtime-alpha")
            .expect("404 ok"),
        None
    );

    // Default selection (no overrides) still validates against readiness alone.
    let default_sel = normalize_runtime_selection(
        &RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: None,
            effort: None,
            tier: None,
        },
        Some(&readiness),
        None,
        None,
    )
    .expect("default selection");
    assert_eq!(default_sel.model, None);

    // Explicit unverified model fails closed when catalog/run-options are unavailable.
    assert!(matches!(
        normalize_runtime_selection(
            &RuntimeSelection {
                agent_id: "runtime-alpha".into(),
                model: Some("unverified-model".into()),
                effort: None,
                tier: None,
            },
            Some(&readiness),
            None,
            None,
        ),
        Err(RuntimeSelectionError::ModelNotOffered { .. })
    ));

    // Malformed 200 responses fail closed as Transport errors.
    server.set_route("/api/v1/models/catalog", 200, r#"{"unexpected":true}"#);
    assert!(matches!(
        authority.model_catalog(None, false),
        Err(ServiceError::Transport { .. })
    ));
    server.set_route(
        "/api/v1/agents/runtime-alpha/run-options",
        200,
        r#"{"models":"invalid"}"#,
    );
    assert!(matches!(
        authority.agent_run_options("runtime-alpha"),
        Err(ServiceError::Transport { .. })
    ));

    // Empty agent_id and control characters fail closed before any network call.
    assert!(matches!(
        authority.agent_run_options("   "),
        Err(ServiceError::EmptyField("agent_id"))
    ));
    assert!(matches!(
        authority.model_catalog(Some("bad\nid"), false),
        Err(ServiceError::Transport { .. })
    ));

    // Unauthorized token fails closed even when endpoints would otherwise 404.
    let mut bad_auth = server.authority();
    bad_auth
        .set_bearer_token("wrong-token")
        .expect("replace token");
    assert!(matches!(
        bad_auth.agent_run_options("runtime-alpha"),
        Err(ServiceError::Unauthorized { .. })
    ));
    assert!(matches!(
        bad_auth.model_catalog(None, false),
        Err(ServiceError::Unauthorized { .. })
    ));
}
