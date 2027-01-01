//! Provider-neutral first-run runtime and model readiness projection.
//!
//! This module only interprets the read-only `GET /api/v1/runtimes` snapshot
//! published by released CueMesh `v0.20.0`. It never launches a runtime,
//! starts a session, reads account or billing data, stores credentials, or
//! schedules work. Upstream availability is reported verbatim; simulated
//! fixture data is never presented as an actual provider readiness result.

use std::collections::{BTreeMap, BTreeSet};

/// Lifecycle state of the upstream discovery snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryState {
    /// At least one local probe is still in flight (`discovery_pending = true`).
    Pending,
    /// Upstream discovery has settled (`discovery_pending = false`).
    Settled,
    /// The `discovery_pending` field was absent; no settled claim is made.
    Unknown,
}

/// Provider-neutral readiness derived strictly from upstream evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadinessState {
    /// Upstream reports a usable entrypoint (`available = true`).
    Ready,
    /// At least one local runtime availability is `checking`.
    Checking,
    /// At least one local runtime has `installed = true` but is not available.
    SetupNeeded,
    /// No installed runtime or usable entrypoint was reported.
    NoRuntime,
    /// The snapshot did not declare the v0.20.0 discovery fields.
    UnsupportedSnapshot,
}

impl ReadinessState {
    fn as_wire(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Checking => "checking",
            Self::SetupNeeded => "setup_needed",
            Self::NoRuntime => "no_runtime",
            Self::UnsupportedSnapshot => "unsupported_snapshot",
        }
    }
}

/// One installed local runtime reported in `local_discovery.runtimes`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalRuntimeReadiness {
    pub id: String,
    pub name: Option<String>,
    pub installed: bool,
    /// Verbatim upstream `availability` enum, e.g. `available`, `needs_login`,
    /// `needs_configuration`, `needs_verification`, `unavailable`, `missing`.
    pub availability: Option<String>,
}

/// One registered agent's entrypoint readiness from `runtimes[]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EntrypointReadiness {
    pub agent_id: String,
    pub protocol: String,
    pub transport: Option<String>,
    pub configured: bool,
    pub available: bool,
    /// Upstream session/model control capabilities, when declared.
    pub controls: BTreeSet<String>,
}

/// Read-only first-run readiness view projected from one upstream snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstRunReadiness {
    pub state: ReadinessState,
    pub discovery: DiscoveryState,
    pub execution_host: Option<String>,
    pub default_agent_id: Option<String>,
    pub recommendation_pending: bool,
    pub installed_commands: Vec<String>,
    pub local_runtimes: Vec<LocalRuntimeReadiness>,
    pub entrypoints: Vec<EntrypointReadiness>,
}

impl FirstRunReadiness {
    /// Serialize the projection into a JSON string without adding secrets,
    /// account data, or execution receipts.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        out.push_str(&format!("\"state\":\"{}\"", self.state.as_wire()));
        out.push_str(&format!(
            ",\"discovery\":\"{}\"",
            match self.discovery {
                DiscoveryState::Pending => "pending",
                DiscoveryState::Settled => "settled",
                DiscoveryState::Unknown => "unknown",
            }
        ));
        push_optional_str(&mut out, "execution_host", self.execution_host.as_deref());
        push_optional_str(
            &mut out,
            "default_agent_id",
            self.default_agent_id.as_deref(),
        );
        out.push_str(&format!(
            ",\"recommendation_pending\":{}",
            self.recommendation_pending
        ));
        out.push_str(",\"installed_commands\":[");
        for (i, command) in self.installed_commands.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&json_string(command));
        }
        out.push_str("],\"local_runtimes\":[");
        for (i, item) in self.local_runtimes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!("{{\"id\":{}", json_string(&item.id)));
            push_optional_str(&mut out, "name", item.name.as_deref());
            out.push_str(&format!(",\"installed\":{}", item.installed));
            push_optional_str(&mut out, "availability", item.availability.as_deref());
            out.push('}');
        }
        out.push_str("],\"entrypoints\":[");
        for (i, item) in self.entrypoints.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"agent_id\":{},\"protocol\":{}",
                json_string(&item.agent_id),
                json_string(&item.protocol)
            ));
            push_optional_str(&mut out, "transport", item.transport.as_deref());
            out.push_str(&format!(
                ",\"configured\":{},\"available\":{},\"controls\":[",
                item.configured, item.available
            ));
            for (j, control) in item.controls.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(control));
            }
            out.push_str("]}");
        }
        out.push_str("]}");
        out
    }
}

fn push_optional_str(out: &mut String, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        out.push_str(&format!(",\"{key}\":{}", json_string(value)));
    }
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

use crate::http_wire::JsonValue;

fn optional_bool(value: Option<&JsonValue>, field: &str) -> Result<Option<bool>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(format!("field `{field}` must be a boolean")),
    }
}

fn optional_str<'a>(value: Option<&'a JsonValue>, field: &str) -> Result<Option<&'a str>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(format!("field `{field}` must be a string")),
    }
}

fn optional_object<'a>(
    value: Option<&'a JsonValue>,
    field: &str,
) -> Result<Option<&'a BTreeMap<String, JsonValue>>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value @ JsonValue::Object(_)) => Ok(value.as_object()),
        Some(_) => Err(format!("field `{field}` must be an object")),
    }
}

fn optional_array<'a>(
    value: Option<&'a JsonValue>,
    field: &str,
) -> Result<&'a [JsonValue], String> {
    match value {
        None | Some(JsonValue::Null) => Ok(&[]),
        Some(JsonValue::Array(items)) => Ok(items.as_slice()),
        Some(_) => Err(format!("field `{field}` must be an array")),
    }
}

fn unsupported_snapshot(value: &JsonValue) -> FirstRunReadiness {
    FirstRunReadiness {
        state: ReadinessState::UnsupportedSnapshot,
        discovery: DiscoveryState::Unknown,
        execution_host: value.get_str("execution_host").map(str::to_string),
        default_agent_id: None,
        recommendation_pending: false,
        installed_commands: Vec::new(),
        local_runtimes: Vec::new(),
        entrypoints: Vec::new(),
    }
}

/// Project a raw `GET /api/v1/runtimes` JSON payload into a provider-neutral
/// first-run readiness view.
///
/// Payloads lacking the v0.20.0 `local_discovery` object are classified as
/// `UnsupportedSnapshot` so callers never mistake an older authority for a
/// host with no installed runtimes. Present fields with invalid types are
/// rejected instead of being downgraded into `Ready` or `NoRuntime` claims.
pub fn project_first_run_readiness(raw: &str) -> Result<FirstRunReadiness, String> {
    let value = crate::http_wire::parse_json(raw)?;
    let Some(local_discovery) = optional_object(value.get("local_discovery"), "local_discovery")?
    else {
        return Ok(unsupported_snapshot(&value));
    };

    let discovery = match optional_bool(value.get("discovery_pending"), "discovery_pending")? {
        Some(true) => DiscoveryState::Pending,
        Some(false) => DiscoveryState::Settled,
        None => DiscoveryState::Unknown,
    };

    let mut local_runtimes = Vec::new();
    for item in optional_array(local_discovery.get("runtimes"), "local_discovery.runtimes")? {
        let object = optional_object(Some(item), "local_discovery.runtimes[]")?
            .ok_or("local_discovery.runtimes[] must be an object")?;
        let Some(id) = optional_str(object.get("id"), "local_discovery.runtimes[].id")? else {
            return Err("local_discovery.runtimes[].id must be a string".into());
        };
        let installed = optional_bool(
            object.get("installed"),
            "local_discovery.runtimes[].installed",
        )?
        .unwrap_or(false);
        let availability = optional_str(
            object.get("availability"),
            "local_discovery.runtimes[].availability",
        )?
        .map(str::to_string);
        local_runtimes.push(LocalRuntimeReadiness {
            id: id.to_string(),
            name: optional_str(object.get("name"), "local_discovery.runtimes[].name")?
                .map(str::to_string),
            installed,
            availability,
        });
    }

    let mut entrypoints = Vec::new();
    for runtime in optional_array(value.get("runtimes"), "runtimes")? {
        let object =
            optional_object(Some(runtime), "runtimes[]")?.ok_or("runtimes[] must be an object")?;
        let Some(agent_id) = optional_str(object.get("agent_id"), "runtimes[].agent_id")? else {
            return Err("runtimes[].agent_id must be a string".into());
        };
        if let Some(entries) = optional_object(object.get("entrypoints"), "runtimes[].entrypoints")?
        {
            for (protocol, entry) in entries {
                let entry_object =
                    optional_object(Some(entry), "runtimes[].entrypoints.<protocol>")?
                        .ok_or("runtimes[].entrypoints.<protocol> must be an object")?;
                entrypoints.push(EntrypointReadiness {
                    agent_id: agent_id.to_string(),
                    protocol: protocol.clone(),
                    transport: optional_str(
                        entry_object.get("transport"),
                        "runtimes[].entrypoints.<protocol>.transport",
                    )?
                    .map(str::to_string),
                    configured: optional_bool(
                        entry_object.get("configured"),
                        "runtimes[].entrypoints.<protocol>.configured",
                    )?
                    .unwrap_or(false),
                    available: optional_bool(
                        entry_object.get("available"),
                        "runtimes[].entrypoints.<protocol>.available",
                    )?
                    .unwrap_or(false),
                    controls: control_keys(entry_object.get("controls"))?,
                });
            }
        }
    }
    entrypoints.sort_by(|a, b| (&a.agent_id, &a.protocol).cmp(&(&b.agent_id, &b.protocol)));

    let state = if discovery == DiscoveryState::Pending
        || local_runtimes
            .iter()
            .any(|item| item.availability.as_deref() == Some("checking"))
    {
        ReadinessState::Checking
    } else if entrypoints.iter().any(|item| item.available) {
        ReadinessState::Ready
    } else if local_runtimes.iter().any(|item| item.installed) {
        ReadinessState::SetupNeeded
    } else {
        ReadinessState::NoRuntime
    };

    Ok(FirstRunReadiness {
        state,
        discovery,
        execution_host: optional_str(value.get("execution_host"), "execution_host")?
            .map(str::to_string),
        default_agent_id: optional_str(value.get("default_agent_id"), "default_agent_id")?
            .map(str::to_string),
        recommendation_pending: optional_bool(
            value.get("recommendation_pending"),
            "recommendation_pending",
        )?
        .unwrap_or(false),
        installed_commands: installed_commands_from(&value)?,
        local_runtimes,
        entrypoints,
    })
}

fn installed_commands_from(value: &JsonValue) -> Result<Vec<String>, String> {
    let mut ids = Vec::new();
    for item in optional_array(value.get("installed_commands"), "installed_commands")? {
        let object = optional_object(Some(item), "installed_commands[]")?
            .ok_or("installed_commands[] must be an object")?;
        let Some(id) = optional_str(object.get("id"), "installed_commands[].id")? else {
            return Err("installed_commands[].id must be a string".into());
        };
        ids.push(id.to_string());
    }
    Ok(ids)
}

fn control_keys(value: Option<&JsonValue>) -> Result<BTreeSet<String>, String> {
    Ok(
        optional_object(value, "runtimes[].entrypoints.<protocol>.controls")?
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default(),
    )
}

/// Extract only the installed command IDs from a `GET /api/v1/runtimes`
/// payload as declared by `installed_commands`.
pub fn installed_command_ids(raw: &str) -> Result<Vec<String>, String> {
    let value = crate::http_wire::parse_json(raw)?;
    installed_commands_from(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_fields_with_wrong_types_are_rejected() {
        let cases = [
            r#"{"local_discovery":{"runtimes":[]},"discovery_pending":"true","runtimes":[{"agent_id":"a","entrypoints":{"acp":{"available":true}}}]}"#,
            r#"{"local_discovery":{"runtimes":"invalid"}}"#,
            r#"{"local_discovery":{"runtimes":[{"id":"codex","installed":"yes"}]}}"#,
            r#"{"local_discovery":{"runtimes":[]},"runtimes":"invalid"}"#,
            r#"{"local_discovery":{"runtimes":[]},"installed_commands":[{"id":7}]}"#,
            r#"{"local_discovery":{"runtimes":[]},"default_agent_id":42}"#,
            r#"{"local_discovery":{"runtimes":[]},"recommendation_pending":"false"}"#,
        ];
        for raw in cases {
            assert!(
                project_first_run_readiness(raw).is_err(),
                "malformed discovery evidence must fail closed: {raw}"
            );
            assert!(installed_command_ids(raw).is_err() || !raw.contains("installed_commands"));
        }
    }

    #[test]
    fn older_snapshot_fails_closed_as_unsupported() {
        let readiness = project_first_run_readiness(
            r#"{"execution_host":"service","runtimes":[{"agent_id":"a","entrypoints":{"acp":{"available":true}}}]}"#,
        )
        .expect("parse");
        assert_eq!(readiness.state, ReadinessState::UnsupportedSnapshot);
        assert_eq!(readiness.discovery, DiscoveryState::Unknown);
        assert!(readiness.entrypoints.is_empty());
        assert_eq!(readiness.execution_host.as_deref(), Some("service"));
    }

    #[test]
    fn malformed_json_is_rejected() {
        assert!(project_first_run_readiness("{").is_err());
        assert!(installed_command_ids("not-json").is_err());
    }
}
