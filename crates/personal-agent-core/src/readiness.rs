//! Provider-neutral runtime readiness, model catalog, run-options, and
//! runtime selection projections.
//!
//! This module only interprets read-only upstream CueMesh discovery snapshots
//! (`GET /api/v1/runtimes`, `GET /api/v1/models/catalog`, and
//! `GET /api/v1/agents/{id}/run-options`). It never launches a runtime, starts
//! a session, reads account or billing data, stores credentials, embeds
//! vendor model allow-lists, or schedules work. Upstream availability and
//! offered options are reported verbatim; simulated fixture data is never
//! presented as an actual provider readiness result.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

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
    /// Returns true only when this snapshot is supported and upstream reports
    /// an available entrypoint for `agent_id`.
    pub fn is_agent_available(&self, agent_id: &str) -> bool {
        if self.state == ReadinessState::UnsupportedSnapshot {
            return false;
        }
        self.entrypoints
            .iter()
            .any(|ep| ep.agent_id == agent_id && ep.available)
    }

    /// Sorted, deduplicated agent IDs with at least one available upstream
    /// entrypoint (empty when the snapshot is unsupported).
    pub fn available_agent_ids(&self) -> Vec<&str> {
        if self.state == ReadinessState::UnsupportedSnapshot {
            return Vec::new();
        }
        let mut ids = Vec::new();
        for ep in &self.entrypoints {
            if ep.available && ids.last().copied() != Some(ep.agent_id.as_str()) {
                ids.push(ep.agent_id.as_str());
            }
        }
        ids
    }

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

/// One reasoning-effort option advertised by upstream CueMesh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReasoningOption {
    pub value: String,
    pub label: String,
}

/// One service-tier option advertised by upstream CueMesh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceTierOption {
    pub value: String,
    pub label: String,
}

/// One model option advertised by CueMesh `GET /api/v1/models/catalog` or
/// `GET /api/v1/agents/{id}/run-options`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelOption {
    pub value: String,
    pub label: String,
    pub provider: Option<String>,
    pub source: Option<String>,
    pub vision: bool,
    pub is_default: bool,
    pub efforts: Vec<ReasoningOption>,
    pub default_effort: Option<String>,
}

/// All catalog models and run-control options projected for one runtime/agent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeModels {
    pub agent_id: String,
    pub default_model: Option<String>,
    pub models: Vec<ModelOption>,
    pub efforts: Vec<ReasoningOption>,
    pub tiers: Vec<ServiceTierOption>,
    pub sources: Vec<String>,
    pub generated_at: Option<String>,
}

impl RuntimeModels {
    /// Find an offered model by exact upstream value.
    pub fn model(&self, value: &str) -> Option<&ModelOption> {
        self.models.iter().find(|item| item.value == value)
    }

    /// Returns true if `effort` is advertised by upstream for `model` (if the
    /// model defines per-model efforts) or for this runtime overall.
    pub fn supports_effort(&self, effort: &str, model: Option<&str>) -> bool {
        let model_efforts = model
            .and_then(|id| self.model(id))
            .map(|m| m.efforts.as_slice())
            .filter(|list| !list.is_empty());
        let list = model_efforts.unwrap_or(self.efforts.as_slice());
        list.iter()
            .any(|item| item.value.eq_ignore_ascii_case(effort))
    }

    /// Returns true if `tier` is advertised by upstream for this runtime.
    pub fn supports_tier(&self, tier: &str) -> bool {
        self.tiers
            .iter()
            .any(|item| item.value.eq_ignore_ascii_case(tier))
    }
}

/// Read-only projection of CueMesh `GET /api/v1/models/catalog`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCatalogSnapshot {
    pub runtimes: Vec<RuntimeModels>,
    pub generated_at: Option<String>,
}

impl ModelCatalogSnapshot {
    /// Look up projected models for a single runtime/agent by ID.
    pub fn runtime(&self, agent_id: &str) -> Option<&RuntimeModels> {
        self.runtimes.iter().find(|item| item.agent_id == agent_id)
    }

    /// Serialize the catalog projection into deterministic JSON without secrets.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"runtimes\":[");
        for (i, rt) in self.runtimes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_runtime_models_json(&mut out, rt);
        }
        out.push(']');
        push_optional_str(&mut out, "generated_at", self.generated_at.as_deref());
        out.push('}');
        out
    }
}

/// Read-only projection of CueMesh `GET /api/v1/agents/{id}/run-options`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentRunOptionsSnapshot {
    pub agent_id: String,
    pub default_model: Option<String>,
    pub models: Vec<ModelOption>,
    pub efforts: Vec<ReasoningOption>,
    pub tiers: Vec<ServiceTierOption>,
    pub fast_models: Vec<String>,
}

impl AgentRunOptionsSnapshot {
    /// Find an offered model by exact upstream value.
    pub fn model(&self, value: &str) -> Option<&ModelOption> {
        self.models.iter().find(|item| item.value == value)
    }

    /// Returns true if `effort` is advertised by upstream for `model` (if the
    /// model defines per-model efforts) or for this agent overall.
    pub fn supports_effort(&self, effort: &str, model: Option<&str>) -> bool {
        let model_efforts = model
            .and_then(|id| self.model(id))
            .map(|m| m.efforts.as_slice())
            .filter(|list| !list.is_empty());
        let list = model_efforts.unwrap_or(self.efforts.as_slice());
        list.iter()
            .any(|item| item.value.eq_ignore_ascii_case(effort))
    }

    /// Returns true if `tier` is advertised by upstream for this agent.
    pub fn supports_tier(&self, tier: &str) -> bool {
        self.tiers
            .iter()
            .any(|item| item.value.eq_ignore_ascii_case(tier))
    }

    /// Serialize the run-options projection into deterministic JSON.
    pub fn to_json(&self) -> String {
        let mut out = format!("{{\"agent_id\":{}", json_string(&self.agent_id));
        push_optional_str(&mut out, "default_model", self.default_model.as_deref());
        out.push_str(",\"models\":");
        write_models_json(&mut out, &self.models);
        out.push_str(",\"efforts\":");
        write_reasoning_options_json(&mut out, &self.efforts);
        out.push_str(",\"tiers\":");
        write_tier_options_json(&mut out, &self.tiers);
        out.push_str(",\"fast_models\":");
        write_string_array_json(&mut out, &self.fast_models);
        out.push('}');
        out
    }
}

/// Caller-requested runtime, model, reasoning effort, and service tier
/// validated strictly against upstream CueMesh readiness, catalog, and
/// run-options snapshots (zero hardcoded model allow-lists).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeSelection {
    pub agent_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub tier: Option<String>,
}

impl RuntimeSelection {
    /// Validate and normalize this selection strictly against upstream
    /// snapshots, trimming whitespace, converting blank overrides to `None`,
    /// resolving upstream-declared defaults when present, and canonicalizing
    /// effort/tier casing to exact upstream wire values.
    pub fn normalize(
        &self,
        readiness: Option<&FirstRunReadiness>,
        catalog: Option<&ModelCatalogSnapshot>,
        run_options: Option<&AgentRunOptionsSnapshot>,
    ) -> Result<Self, RuntimeSelectionError> {
        normalize_runtime_selection(self, readiness, catalog, run_options)
    }

    /// Validate this selection against upstream snapshots without returning
    /// the normalized copy.
    pub fn validate(
        &self,
        readiness: Option<&FirstRunReadiness>,
        catalog: Option<&ModelCatalogSnapshot>,
        run_options: Option<&AgentRunOptionsSnapshot>,
    ) -> Result<(), RuntimeSelectionError> {
        validate_runtime_selection(self, readiness, catalog, run_options)
    }
}

/// Fail-closed validation errors for [`RuntimeSelection`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeSelectionError {
    EmptyAgentId,
    ControlCharacter { field: &'static str },
    UnsupportedReadinessSnapshot,
    AgentNotAvailable { agent_id: String },
    RunOptionsAgentMismatch { expected: String, actual: String },
    ModelNotOffered { agent_id: String, model: String },
    EffortNotOffered { agent_id: String, effort: String },
    TierNotOffered { agent_id: String, tier: String },
}

impl fmt::Display for RuntimeSelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAgentId => write!(f, "runtime selection requires a non-empty agent_id"),
            Self::ControlCharacter { field } => {
                write!(
                    f,
                    "runtime selection field `{field}` contains a control character"
                )
            }
            Self::UnsupportedReadinessSnapshot => write!(
                f,
                "cannot validate runtime selection against an unsupported readiness snapshot"
            ),
            Self::AgentNotAvailable { agent_id } => {
                write!(
                    f,
                    "agent `{agent_id}` is not reported as available by upstream readiness"
                )
            }
            Self::RunOptionsAgentMismatch { expected, actual } => write!(
                f,
                "run-options snapshot belongs to agent `{actual}`, expected `{expected}`"
            ),
            Self::ModelNotOffered { agent_id, model } => write!(
                f,
                "model `{model}` is not advertised by upstream for agent `{agent_id}`"
            ),
            Self::EffortNotOffered { agent_id, effort } => write!(
                f,
                "reasoning effort `{effort}` is not advertised by upstream for agent `{agent_id}`"
            ),
            Self::TierNotOffered { agent_id, tier } => write!(
                f,
                "service tier `{tier}` is not advertised by upstream for agent `{agent_id}`"
            ),
        }
    }
}

impl std::error::Error for RuntimeSelectionError {}

fn write_runtime_models_json(out: &mut String, rt: &RuntimeModels) {
    out.push_str(&format!("{{\"agent_id\":{}", json_string(&rt.agent_id)));
    push_optional_str(out, "default_model", rt.default_model.as_deref());
    out.push_str(",\"models\":");
    write_models_json(out, &rt.models);
    out.push_str(",\"efforts\":");
    write_reasoning_options_json(out, &rt.efforts);
    out.push_str(",\"tiers\":");
    write_tier_options_json(out, &rt.tiers);
    out.push_str(",\"sources\":");
    write_string_array_json(out, &rt.sources);
    push_optional_str(out, "generated_at", rt.generated_at.as_deref());
    out.push('}');
}

fn write_models_json(out: &mut String, models: &[ModelOption]) {
    out.push('[');
    for (i, item) in models.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"value\":{},\"label\":{}",
            json_string(&item.value),
            json_string(&item.label)
        ));
        push_optional_str(out, "provider", item.provider.as_deref());
        push_optional_str(out, "source", item.source.as_deref());
        out.push_str(&format!(
            ",\"vision\":{},\"default\":{}",
            item.vision, item.is_default
        ));
        if !item.efforts.is_empty() {
            out.push_str(",\"efforts\":");
            write_reasoning_options_json(out, &item.efforts);
        }
        push_optional_str(out, "default_effort", item.default_effort.as_deref());
        out.push('}');
    }
    out.push(']');
}

fn write_reasoning_options_json(out: &mut String, options: &[ReasoningOption]) {
    out.push('[');
    for (i, item) in options.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"value\":{},\"label\":{}}}",
            json_string(&item.value),
            json_string(&item.label)
        ));
    }
    out.push(']');
}

fn write_tier_options_json(out: &mut String, options: &[ServiceTierOption]) {
    out.push('[');
    for (i, item) in options.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"value\":{},\"label\":{}}}",
            json_string(&item.value),
            json_string(&item.label)
        ));
    }
    out.push(']');
}

fn write_string_array_json(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&json_string(item));
    }
    out.push(']');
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
    project_first_run_readiness_value(&value)
}

pub(crate) fn project_first_run_readiness_value(
    value: &JsonValue,
) -> Result<FirstRunReadiness, String> {
    let Some(local_discovery) = optional_object(value.get("local_discovery"), "local_discovery")?
    else {
        return Ok(unsupported_snapshot(value));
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
        installed_commands: installed_commands_from(value)?,
        local_runtimes,
        entrypoints,
    })
}

fn clean_option_str(raw: &str, field: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("field `{field}` must not be empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "field `{field}` must not contain control characters"
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_string_map(
    value: Option<&JsonValue>,
    field: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    let Some(obj) = optional_object(value, field)? else {
        return Ok(map);
    };
    for (k, v) in obj {
        let label = optional_str(Some(v), field)?
            .ok_or_else(|| format!("field `{field}.{k}` must be a string"))?;
        let trimmed = label.trim();
        if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
            map.insert(k.clone(), trimmed.to_string());
        }
    }
    Ok(map)
}

fn parse_string_vec(value: Option<&JsonValue>, field: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in optional_array(value, field)? {
        let raw = optional_str(Some(item), field)?
            .ok_or_else(|| format!("entries in `{field}` must be strings"))?;
        let clean = clean_option_str(raw, field)?;
        if seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    Ok(out)
}

fn parse_reasoning_options(
    value: Option<&JsonValue>,
    field: &str,
) -> Result<Vec<ReasoningOption>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in optional_array(value, field)? {
        let (val, label) = match item {
            JsonValue::String(s) => {
                let v = clean_option_str(s, field)?;
                (v.clone(), v)
            }
            JsonValue::Object(map) => {
                let raw_val = optional_str(map.get("value").or_else(|| map.get("id")), field)?
                    .ok_or_else(|| format!("entries in `{field}` must declare string `value`"))?;
                let v = clean_option_str(raw_val, field)?;
                let lbl = optional_str(map.get("label"), field)?
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_string)
                    .unwrap_or_else(|| v.clone());
                (v, lbl)
            }
            _ => {
                return Err(format!(
                    "entries in `{field}` must be strings or option objects"
                ));
            }
        };
        if seen.insert(val.clone()) {
            out.push(ReasoningOption { value: val, label });
        }
    }
    Ok(out)
}

fn parse_tier_options(
    value: Option<&JsonValue>,
    field: &str,
) -> Result<Vec<ServiceTierOption>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in optional_array(value, field)? {
        let (val, label) = match item {
            JsonValue::String(s) => {
                let v = clean_option_str(s, field)?;
                (v.clone(), v)
            }
            JsonValue::Object(map) => {
                let raw_val = optional_str(map.get("value").or_else(|| map.get("id")), field)?
                    .ok_or_else(|| format!("entries in `{field}` must declare string `value`"))?;
                let v = clean_option_str(raw_val, field)?;
                let lbl = optional_str(map.get("label"), field)?
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_string)
                    .unwrap_or_else(|| v.clone());
                (v, lbl)
            }
            _ => {
                return Err(format!(
                    "entries in `{field}` must be strings or option objects"
                ));
            }
        };
        if seen.insert(val.clone()) {
            out.push(ServiceTierOption { value: val, label });
        }
    }
    Ok(out)
}

fn parse_model_options(
    value: Option<&JsonValue>,
    labels: &BTreeMap<String, String>,
    field: &str,
) -> Result<Vec<ModelOption>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in optional_array(value, field)? {
        let option = match item {
            JsonValue::String(s) => {
                let val = clean_option_str(s, field)?;
                let label = labels.get(&val).cloned().unwrap_or_else(|| val.clone());
                ModelOption {
                    value: val,
                    label,
                    provider: None,
                    source: None,
                    vision: false,
                    is_default: false,
                    efforts: Vec::new(),
                    default_effort: None,
                }
            }
            JsonValue::Object(map) => {
                let raw_val = optional_str(map.get("value").or_else(|| map.get("id")), field)?
                    .ok_or_else(|| format!("entries in `{field}` must declare string `value`"))?;
                let val = clean_option_str(raw_val, field)?;
                let label = optional_str(map.get("label"), field)?
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_string)
                    .or_else(|| labels.get(&val).cloned())
                    .unwrap_or_else(|| val.clone());
                let provider = optional_str(map.get("provider"), "models[].provider")?
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_string);
                let source = optional_str(map.get("source"), "models[].source")?
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .map(str::to_string);
                let vision = optional_bool(map.get("vision"), "models[].vision")?.unwrap_or(false);
                let is_default =
                    optional_bool(map.get("default"), "models[].default")?.unwrap_or(false);
                let efforts = parse_reasoning_options(map.get("efforts"), "models[].efforts")?;
                let default_effort =
                    optional_str(map.get("default_effort"), "models[].default_effort")?
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| clean_option_str(s, "models[].default_effort"))
                        .transpose()?;
                ModelOption {
                    value: val,
                    label,
                    provider,
                    source,
                    vision,
                    is_default,
                    efforts,
                    default_effort,
                }
            }
            _ => {
                return Err(format!(
                    "entries in `{field}` must be strings or model objects"
                ));
            }
        };
        if seen.insert(option.value.clone()) {
            out.push(option);
        }
    }
    Ok(out)
}

fn parse_runtime_models_object(
    object: &BTreeMap<String, JsonValue>,
    fallback_agent_id: Option<&str>,
    field_prefix: &str,
) -> Result<RuntimeModels, String> {
    let declared_agent = optional_str(
        object.get("agent").or_else(|| object.get("agent_id")),
        "agent",
    )?
    .map(|raw| clean_option_str(raw, "agent"))
    .transpose()?;
    let agent_id = match (declared_agent, fallback_agent_id) {
        (Some(declared), Some(expected)) if declared != expected => {
            return Err(format!(
                "{field_prefix} agent mismatch: expected `{expected}`, upstream returned `{declared}`"
            ));
        }
        (Some(declared), _) => declared,
        (None, Some(expected)) => clean_option_str(expected, "agent")?,
        (None, None) => {
            return Err(format!(
                "{field_prefix} must declare string `agent` or `agent_id`"
            ));
        }
    };
    let labels = parse_string_map(object.get("model_labels"), "model_labels")?;
    let models = parse_model_options(object.get("models"), &labels, "models")?;
    let efforts = parse_reasoning_options(object.get("efforts"), "efforts")?;
    let tiers = parse_tier_options(object.get("tiers"), "tiers")?;
    let sources = parse_string_vec(object.get("sources"), "sources")?;
    let default_model = optional_str(object.get("default_model"), "default_model")?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clean_option_str(s, "default_model"))
        .transpose()?;
    let generated_at = optional_str(object.get("generated_at"), "generated_at")?
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_string);

    Ok(RuntimeModels {
        agent_id,
        default_model,
        models,
        efforts,
        tiers,
        sources,
        generated_at,
    })
}

/// Project a raw `GET /api/v1/models/catalog` JSON payload (either multi-agent
/// `{"agents":[...]}` or single-agent `{"agent":"...","models":[...]}`) into a
/// provider-neutral [`ModelCatalogSnapshot`].
///
/// Fails closed on malformed JSON, wrong field types, or payloads lacking both
/// `agents` and `models`.
pub fn project_model_catalog(raw: &str) -> Result<ModelCatalogSnapshot, String> {
    project_model_catalog_for_agent(raw, None)
}

/// Project a raw `GET /api/v1/models/catalog[?agent={id}]` payload while
/// optionally binding single-agent responses to `expected_agent_id`.
pub fn project_model_catalog_for_agent(
    raw: &str,
    expected_agent_id: Option<&str>,
) -> Result<ModelCatalogSnapshot, String> {
    let value = crate::http_wire::parse_json(raw)?;
    project_model_catalog_value(&value, expected_agent_id)
}

pub(crate) fn project_model_catalog_value(
    value: &JsonValue,
    expected_agent_id: Option<&str>,
) -> Result<ModelCatalogSnapshot, String> {
    let root = optional_object(Some(value), "model_catalog")?
        .ok_or_else(|| "model catalog payload must be a JSON object".to_string())?;
    let generated_at = optional_str(root.get("generated_at"), "generated_at")?
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_string);

    if let Some(agents_val) = root.get("agents") {
        let items = optional_array(Some(agents_val), "agents")?;
        let mut runtimes = Vec::with_capacity(items.len());
        let mut seen_agents = BTreeSet::new();
        for item in items {
            let obj = optional_object(Some(item), "agents[]")?
                .ok_or_else(|| "agents[] entry must be an object".to_string())?;
            let runtime = parse_runtime_models_object(obj, None, "agents[]")?;
            if seen_agents.insert(runtime.agent_id.clone()) {
                runtimes.push(runtime);
            }
        }
        return Ok(ModelCatalogSnapshot {
            runtimes,
            generated_at,
        });
    }

    if root.contains_key("models") {
        let runtime = parse_runtime_models_object(root, expected_agent_id, "model_catalog")?;
        let top_generated = generated_at.or_else(|| runtime.generated_at.clone());
        return Ok(ModelCatalogSnapshot {
            runtimes: vec![runtime],
            generated_at: top_generated,
        });
    }

    Err("model catalog payload must contain `agents` or `models`".into())
}

/// Project a raw `GET /api/v1/agents/{id}/run-options` JSON payload into a
/// provider-neutral [`AgentRunOptionsSnapshot`].
///
/// Fails closed on empty `agent_id`, malformed JSON, wrong field types, or
/// objects lacking all of `models`, `efforts`, and `tiers`.
pub fn project_agent_run_options(
    agent_id: &str,
    raw: &str,
) -> Result<AgentRunOptionsSnapshot, String> {
    let value = crate::http_wire::parse_json(raw)?;
    project_agent_run_options_value(agent_id, &value)
}

pub(crate) fn project_agent_run_options_value(
    agent_id: &str,
    value: &JsonValue,
) -> Result<AgentRunOptionsSnapshot, String> {
    let clean_agent = clean_option_str(agent_id, "agent_id")?;
    let root = optional_object(Some(value), "run_options")?
        .ok_or_else(|| "run-options payload must be a JSON object".to_string())?;
    if !root.contains_key("models") && !root.contains_key("efforts") && !root.contains_key("tiers")
    {
        return Err(
            "run-options payload must contain at least one of `models`, `efforts`, or `tiers`"
                .into(),
        );
    }
    let labels = parse_string_map(root.get("model_labels"), "model_labels")?;
    let models = parse_model_options(root.get("models"), &labels, "models")?;
    let efforts = parse_reasoning_options(root.get("efforts"), "efforts")?;
    let tiers = parse_tier_options(root.get("tiers"), "tiers")?;
    let fast_models = parse_string_vec(root.get("fast_models"), "fast_models")?;
    let default_model = optional_str(root.get("default_model"), "default_model")?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clean_option_str(s, "default_model"))
        .transpose()?;

    Ok(AgentRunOptionsSnapshot {
        agent_id: clean_agent,
        default_model,
        models,
        efforts,
        tiers,
        fast_models,
    })
}

fn clean_selection_opt(
    value: Option<&str>,
    field: &'static str,
) -> Result<Option<String>, RuntimeSelectionError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err(RuntimeSelectionError::ControlCharacter { field });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

/// Validate and normalize a [`RuntimeSelection`] strictly against upstream
/// CueMesh readiness, model catalog, and agent run-options snapshots.
///
/// Never uses hardcoded model allow-lists or vendor branches:
/// - Rejects empty `agent_id` (auto-recommendation is never silently promoted).
/// - Rejects `UnsupportedSnapshot` or unavailable agents when `readiness` is supplied.
/// - Rejects mismatched `run_options.agent_id`.
/// - Rejects any explicit `model`, `effort`, or `tier` not advertised by the
///   supplied upstream `catalog` or `run_options` snapshots.
/// - Normalizes whitespace/blank overrides to `None`, canonicalizes effort/tier
///   casing to upstream wire values, and resolves upstream-declared defaults
///   (`default_model` / `is_default` / `default_effort`) when omitted.
pub fn normalize_runtime_selection(
    selection: &RuntimeSelection,
    readiness: Option<&FirstRunReadiness>,
    catalog: Option<&ModelCatalogSnapshot>,
    run_options: Option<&AgentRunOptionsSnapshot>,
) -> Result<RuntimeSelection, RuntimeSelectionError> {
    if selection.agent_id.chars().any(char::is_control) {
        return Err(RuntimeSelectionError::ControlCharacter { field: "agent_id" });
    }
    let agent_id = selection.agent_id.trim().to_string();
    if agent_id.is_empty() {
        return Err(RuntimeSelectionError::EmptyAgentId);
    }

    let requested_model = clean_selection_opt(selection.model.as_deref(), "model")?;
    let requested_effort = clean_selection_opt(selection.effort.as_deref(), "effort")?;
    let requested_tier = clean_selection_opt(selection.tier.as_deref(), "tier")?;

    if let Some(readiness) = readiness {
        if readiness.state == ReadinessState::UnsupportedSnapshot {
            return Err(RuntimeSelectionError::UnsupportedReadinessSnapshot);
        }
        if !readiness.is_agent_available(&agent_id) {
            return Err(RuntimeSelectionError::AgentNotAvailable { agent_id });
        }
    }

    if let Some(opts) = run_options
        && opts.agent_id != agent_id
    {
        return Err(RuntimeSelectionError::RunOptionsAgentMismatch {
            expected: agent_id,
            actual: opts.agent_id.clone(),
        });
    }

    let catalog_runtime = catalog.and_then(|snapshot| snapshot.runtime(&agent_id));

    // Merge offered models from upstream catalog + run-options (deduplicated, order preserved).
    let mut offered_models: Vec<&ModelOption> = Vec::new();
    let mut seen_models: BTreeSet<&str> = BTreeSet::new();
    if let Some(rt) = catalog_runtime {
        for m in &rt.models {
            if seen_models.insert(m.value.as_str()) {
                offered_models.push(m);
            }
        }
    }
    if let Some(opts) = run_options {
        for m in &opts.models {
            if seen_models.insert(m.value.as_str()) {
                offered_models.push(m);
            }
        }
    }

    let resolved_model = match requested_model {
        Some(model) => {
            if offered_models.iter().any(|item| item.value == model) {
                Some(model)
            } else {
                return Err(RuntimeSelectionError::ModelNotOffered { agent_id, model });
            }
        }
        None => {
            let declared_default = run_options
                .and_then(|o| o.default_model.as_deref())
                .or_else(|| catalog_runtime.and_then(|r| r.default_model.as_deref()))
                .or_else(|| {
                    offered_models
                        .iter()
                        .find(|m| m.is_default)
                        .map(|m| m.value.as_str())
                });
            declared_default
                .filter(|d| {
                    offered_models.is_empty() || offered_models.iter().any(|m| m.value == *d)
                })
                .map(str::to_string)
        }
    };

    let selected_model_meta = resolved_model
        .as_deref()
        .and_then(|id| offered_models.iter().copied().find(|m| m.value == id));

    // Offered reasoning efforts: per-model efforts take precedence when declared.
    let mut offered_efforts: Vec<&str> = Vec::new();
    let mut seen_efforts: BTreeSet<&str> = BTreeSet::new();
    if let Some(meta) = selected_model_meta
        && !meta.efforts.is_empty()
    {
        for e in &meta.efforts {
            if seen_efforts.insert(e.value.as_str()) {
                offered_efforts.push(e.value.as_str());
            }
        }
    } else {
        if let Some(opts) = run_options {
            for e in &opts.efforts {
                if seen_efforts.insert(e.value.as_str()) {
                    offered_efforts.push(e.value.as_str());
                }
            }
        }
        if let Some(rt) = catalog_runtime {
            for e in &rt.efforts {
                if seen_efforts.insert(e.value.as_str()) {
                    offered_efforts.push(e.value.as_str());
                }
            }
        }
    }

    let resolved_effort = match requested_effort {
        Some(effort) => match match_option_value(&offered_efforts, &effort) {
            Some(canonical) => Some(canonical.to_string()),
            None => return Err(RuntimeSelectionError::EffortNotOffered { agent_id, effort }),
        },
        None => selected_model_meta
            .and_then(|meta| meta.default_effort.as_deref())
            .and_then(|de| {
                if offered_efforts.is_empty() {
                    Some(de.to_string())
                } else {
                    match_option_value(&offered_efforts, de).map(str::to_string)
                }
            }),
    };

    // Offered service tiers: union of run-options and catalog tiers.
    let mut offered_tiers: Vec<&str> = Vec::new();
    let mut seen_tiers: BTreeSet<&str> = BTreeSet::new();
    if let Some(opts) = run_options {
        for t in &opts.tiers {
            if seen_tiers.insert(t.value.as_str()) {
                offered_tiers.push(t.value.as_str());
            }
        }
    }
    if let Some(rt) = catalog_runtime {
        for t in &rt.tiers {
            if seen_tiers.insert(t.value.as_str()) {
                offered_tiers.push(t.value.as_str());
            }
        }
    }

    let resolved_tier = match requested_tier {
        Some(tier) => match match_option_value(&offered_tiers, &tier) {
            Some(canonical) => Some(canonical.to_string()),
            None => return Err(RuntimeSelectionError::TierNotOffered { agent_id, tier }),
        },
        None => None,
    };

    Ok(RuntimeSelection {
        agent_id,
        model: resolved_model,
        effort: resolved_effort,
        tier: resolved_tier,
    })
}

/// Validate a [`RuntimeSelection`] strictly against upstream snapshots.
pub fn validate_runtime_selection(
    selection: &RuntimeSelection,
    readiness: Option<&FirstRunReadiness>,
    catalog: Option<&ModelCatalogSnapshot>,
    run_options: Option<&AgentRunOptionsSnapshot>,
) -> Result<(), RuntimeSelectionError> {
    normalize_runtime_selection(selection, readiness, catalog, run_options).map(|_| ())
}

fn match_option_value<'a>(offered: &[&'a str], requested: &str) -> Option<&'a str> {
    offered
        .iter()
        .copied()
        .find(|&v| v == requested)
        .or_else(|| {
            offered
                .iter()
                .copied()
                .find(|&v| v.eq_ignore_ascii_case(requested))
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
        assert!(project_model_catalog("{").is_err());
        assert!(project_agent_run_options("agent-alpha", "{").is_err());
    }

    #[test]
    fn model_catalog_projects_multi_and_single_agent_payloads() {
        let multi = r#"{
            "agents": [
                {
                    "agent": "runtime-alpha",
                    "default_model": "model-primary",
                    "models": [
                        {
                            "value": "model-primary",
                            "label": "Primary Model",
                            "provider": "provider-a",
                            "source": "run_options",
                            "vision": true,
                            "default": true,
                            "efforts": ["low", "medium", "high"],
                            "default_effort": "medium"
                        },
                        {
                            "value": "model-fast",
                            "label": "Fast Model",
                            "provider": "provider-a",
                            "source": "host_config",
                            "vision": false,
                            "default": false
                        }
                    ],
                    "efforts": [
                        {"value": "low", "label": "Low"},
                        {"value": "high", "label": "High"}
                    ],
                    "tiers": ["standard", "fast"],
                    "sources": ["run_options", "host_config"],
                    "generated_at": "2027-01-01T00:00:00Z"
                }
            ],
            "generated_at": "2027-01-01T00:00:00Z"
        }"#;
        let catalog = project_model_catalog(multi).expect("multi catalog");
        assert_eq!(catalog.runtimes.len(), 1);
        let rt = catalog.runtime("runtime-alpha").expect("runtime-alpha");
        assert_eq!(rt.default_model.as_deref(), Some("model-primary"));
        assert_eq!(rt.models.len(), 2);
        assert!(rt.model("model-primary").expect("m1").vision);
        assert!(rt.supports_effort("medium", Some("model-primary")));
        assert!(!rt.supports_effort("medium", Some("model-fast")));
        assert!(rt.supports_tier("standard"));
        assert!(catalog.to_json().contains("\"runtime-alpha\""));

        let single = r#"{
            "models": [{"value": "model-only", "label": "Only Model"}],
            "efforts": ["medium"],
            "tiers": ["standard"]
        }"#;
        assert!(project_model_catalog(single).is_err());
        let bound = project_model_catalog_for_agent(single, Some("runtime-beta"))
            .expect("single agent bound");
        assert_eq!(bound.runtimes[0].agent_id, "runtime-beta");
        assert_eq!(bound.runtimes[0].models[0].value, "model-only");

        let mismatched = r#"{"agent": "other", "models": []}"#;
        assert!(project_model_catalog_for_agent(mismatched, Some("runtime-beta")).is_err());
    }

    #[test]
    fn agent_run_options_projects_labels_and_rejects_malformed_types() {
        let raw = r#"{
            "models": ["model-a", "model-b"],
            "model_labels": {"model-a": "Alpha Model"},
            "efforts": ["low", "high"],
            "tiers": ["standard", "fast"],
            "fast_models": ["model-b"]
        }"#;
        let opts = project_agent_run_options("runtime-alpha", raw).expect("run options");
        assert_eq!(opts.agent_id, "runtime-alpha");
        assert_eq!(opts.models[0].label, "Alpha Model");
        assert_eq!(opts.models[1].label, "model-b");
        assert!(opts.supports_effort("high", None));
        assert!(opts.supports_tier("fast"));
        assert_eq!(opts.fast_models, vec!["model-b".to_string()]);
        assert!(opts.to_json().contains("\"fast_models\":[\"model-b\"]"));

        for bad in [
            r#"{}"#,
            r#"{"models":"not-an-array"}"#,
            r#"{"models":[42]}"#,
            r#"{"efforts":true}"#,
            r#"{"tiers":{"standard":true}}"#,
            r#"{"models":[],"model_labels":[]}"#,
            r#"{"models":[],"fast_models":"model-b"}"#,
        ] {
            assert!(
                project_agent_run_options("runtime-alpha", bad).is_err(),
                "malformed run-options must fail closed: {bad}"
            );
        }
        assert!(project_agent_run_options("   ", raw).is_err());
    }

    #[test]
    fn runtime_selection_validates_and_normalizes_strictly_from_upstream_snapshots() {
        let readiness = project_first_run_readiness(
            r#"{
                "execution_host": "service",
                "discovery_pending": false,
                "default_agent_id": "runtime-alpha",
                "local_discovery": {
                    "runtimes": [
                        {"id": "runtime-alpha", "installed": true, "availability": "available"},
                        {"id": "runtime-beta", "installed": true, "availability": "needs_login"}
                    ]
                },
                "runtimes": [
                    {"agent_id": "runtime-alpha", "entrypoints": {"acp": {"available": true, "configured": true}}},
                    {"agent_id": "runtime-beta", "entrypoints": {"acp": {"available": false, "configured": true}}}
                ]
            }"#,
        )
        .expect("readiness");
        let catalog = project_model_catalog(
            r#"{
                "agents": [{
                    "agent": "runtime-alpha",
                    "default_model": "model-primary",
                    "models": [
                        {"value": "model-primary", "efforts": ["low", "medium"], "default_effort": "medium"},
                        {"value": "model-pro"}
                    ],
                    "efforts": ["low", "high"],
                    "tiers": ["standard"]
                }]
            }"#,
        )
        .expect("catalog");
        let run_options = project_agent_run_options(
            "runtime-alpha",
            r#"{"models": ["model-pro"], "efforts": ["high"], "tiers": ["standard", "priority"]}"#,
        )
        .expect("run options");

        // Omitted model/effort resolves to upstream declared default_model + default_effort.
        let normalized = RuntimeSelection {
            agent_id: " runtime-alpha ".into(),
            model: Some("   ".into()),
            effort: None,
            tier: Some(" PRIORITY ".into()),
        }
        .normalize(Some(&readiness), Some(&catalog), Some(&run_options))
        .expect("normalize");
        assert_eq!(normalized.agent_id, "runtime-alpha");
        assert_eq!(normalized.model.as_deref(), Some("model-primary"));
        assert_eq!(normalized.effort.as_deref(), Some("medium"));
        assert_eq!(normalized.tier.as_deref(), Some("priority"));

        // Per-model efforts reject an effort not offered on that model even if runtime has it.
        let bad_effort = RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: Some("model-primary".into()),
            effort: Some("high".into()),
            tier: None,
        }
        .validate(Some(&readiness), Some(&catalog), Some(&run_options));
        assert!(matches!(
            bad_effort,
            Err(RuntimeSelectionError::EffortNotOffered { .. })
        ));

        // Unoffered model fails closed — no hardcoded allow-lists.
        let bad_model = RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: Some("unlisted-model".into()),
            effort: None,
            tier: None,
        }
        .validate(Some(&readiness), Some(&catalog), Some(&run_options));
        assert!(matches!(
            bad_model,
            Err(RuntimeSelectionError::ModelNotOffered { .. })
        ));

        // Unavailable agent fails closed.
        let unavailable = RuntimeSelection {
            agent_id: "runtime-beta".into(),
            model: None,
            effort: None,
            tier: None,
        }
        .validate(Some(&readiness), Some(&catalog), None);
        assert!(matches!(
            unavailable,
            Err(RuntimeSelectionError::AgentNotAvailable { .. })
        ));

        // Empty agent_id never silently auto-selects default_agent_id.
        assert_eq!(
            RuntimeSelection::default().validate(Some(&readiness), Some(&catalog), None),
            Err(RuntimeSelectionError::EmptyAgentId)
        );

        // Mismatched run_options agent fails closed.
        let mismatch = RuntimeSelection {
            agent_id: "runtime-alpha".into(),
            model: None,
            effort: None,
            tier: None,
        };
        let other_opts =
            project_agent_run_options("runtime-other", r#"{"models":[],"efforts":[],"tiers":[]}"#)
                .expect("other opts");
        assert!(matches!(
            mismatch.validate(Some(&readiness), Some(&catalog), Some(&other_opts)),
            Err(RuntimeSelectionError::RunOptionsAgentMismatch { .. })
        ));
    }
}
