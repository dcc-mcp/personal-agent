//! Candidate local product contracts and minimal service slice.
//!
//! These types define surface-neutral policy, projections, and the upstream
//! authority boundary. CueMesh remains the sole scheduler, executor, durable
//! store, and permission authority.
#![forbid(unsafe_code)]

/// Target released CueMesh authority version for the integration adapter.
pub const CUEMESH_TARGET_VERSION: &str = "0.19.0";

/// Product policy describes whether to propose an action. It is not a grant.
#[cfg(feature = "policy")]
pub mod policy;

/// Client surfaces project references to upstream-owned identities.
#[cfg(feature = "projection")]
pub mod projection;

/// Minimal service facade over an upstream authority boundary.
#[cfg(feature = "service")]
pub mod service;

/// Two independent disposable client surface adapters for multi-surface tests.
#[cfg(feature = "service")]
pub mod adapters;

/// Minimal zero-dependency HTTP/1.1 loopback and JSON wire helpers.
#[cfg(feature = "http-adapter")]
mod http_wire;

/// Opt-in synchronous HTTP authority adapter for an isolated loopback CueMesh service.
#[cfg(feature = "http-adapter")]
pub mod http_adapter;

/// Surface-neutral voice hygiene, audio conditioning, custom instructions, and
/// live-call session contracts shared by Desktop and Skydive clients.
#[cfg(feature = "voice")]
pub mod voice;

/// Surface-neutral provenance-aware memory recall, explanations, and
/// user-driven correction requests forwarded to the upstream authority.
#[cfg(feature = "memory")]
pub mod memory;
