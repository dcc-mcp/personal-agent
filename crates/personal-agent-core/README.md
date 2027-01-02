# Personal Agent Core SDK

Unpublished, feature-selective Rust library for Personal Agent policy, voice,
readiness, memory and CueMesh authority contracts. MIT licensed. Requires Rust
1.98 or later; the candidate is tested with 1.98.1. This crate has no external
Rust dependencies and does not ship a runtime, daemon, CLI or scheduler.

For a checksum-verified candidate source or native `.crate` extracted to a
local path, pin the exact SDK version and opt into only needed features:

```toml
personal-agent-core = { path = "path/to/personal-agent-core", version = "=0.1.0", default-features = false, features = ["voice"] }
```

A durable-goal client may select `features = ["voice", "http-adapter"]` to use
one existing authorized loopback CueMesh authority. `policy`, `projection`,
`memory`, `readiness`, `kv-cache`, and `service` can also be selected according
to the feature contract. No feature grants authority or starts a service.

The source candidate remains `publish = false`; do not install from a registry
or infer live product compatibility from packaging alone. See the
[SDK consumer guide](https://github.com/dcc-mcp/personal-agent/blob/main/docs/sdk-consumer.md)
for version compatibility, source provenance, and native consumer acceptance.
