//! Two independent disposable client adapters sharing upstream identities.
//!
//! Neither adapter stores grants, schedules tasks, or mints task/receipt IDs.
//! Each maintains only an ephemeral projection updated from upstream replays.

use crate::projection::SurfaceProjection;
use crate::service::{DelegationRecord, PersonalAgentService, ServiceError, UpstreamAuthority};

/// Common read/reconnect contract implemented by disposable client surfaces.
pub trait SurfaceClient {
    fn surface_name(&self) -> &'static str;
    fn is_connected(&self) -> bool;
    fn last_seq(&self) -> u64;
    fn disconnect(&mut self);
    fn current_projection(&self) -> Option<&SurfaceProjection>;
    fn observed_updates(&self) -> &[SurfaceProjection];

    /// Sync missed upstream updates since the client's last observed sequence.
    fn reconnect<A: UpstreamAuthority>(
        &mut self,
        service: &PersonalAgentService<A>,
        session_id: &str,
    ) -> Result<usize, ServiceError>;
}

#[derive(Debug)]
struct AdapterState {
    surface: &'static str,
    connected: bool,
    has_observed: bool,
    last_seq: u64,
    updates: Vec<SurfaceProjection>,
}

impl AdapterState {
    fn new(surface: &'static str) -> Self {
        Self {
            surface,
            connected: true,
            has_observed: false,
            last_seq: 0,
            updates: Vec::new(),
        }
    }

    fn apply(&mut self, record: &DelegationRecord) {
        if self.has_observed && record.seq <= self.last_seq {
            return;
        }
        self.has_observed = true;
        self.last_seq = record.seq;
        self.updates.push(SurfaceProjection {
            surface: self.surface.into(),
            refs: record.refs.clone(),
            phase: record.phase,
            last_seq: record.seq,
        });
    }

    fn reconnect<A: UpstreamAuthority>(
        &mut self,
        service: &PersonalAgentService<A>,
        session_id: &str,
    ) -> Result<usize, ServiceError> {
        let cursor = self.has_observed.then_some(self.last_seq);
        let records = service.replay_since_cursor(session_id, cursor)?;
        let count = records.len();
        for record in &records {
            self.apply(record);
        }
        self.connected = true;
        Ok(count)
    }
}

/// First disposable client adapter representing a command-line surface.
#[derive(Debug)]
pub struct CliClientAdapter {
    state: AdapterState,
}

impl CliClientAdapter {
    pub fn new() -> Self {
        Self {
            state: AdapterState::new("cli"),
        }
    }
}

impl Default for CliClientAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceClient for CliClientAdapter {
    fn surface_name(&self) -> &'static str {
        self.state.surface
    }

    fn is_connected(&self) -> bool {
        self.state.connected
    }

    fn last_seq(&self) -> u64 {
        self.state.last_seq
    }

    fn disconnect(&mut self) {
        self.state.connected = false;
    }

    fn current_projection(&self) -> Option<&SurfaceProjection> {
        self.state.updates.last()
    }

    fn observed_updates(&self) -> &[SurfaceProjection] {
        &self.state.updates
    }

    fn reconnect<A: UpstreamAuthority>(
        &mut self,
        service: &PersonalAgentService<A>,
        session_id: &str,
    ) -> Result<usize, ServiceError> {
        self.state.reconnect(service, session_id)
    }
}

/// Second disposable client adapter representing a companion panel surface.
#[derive(Debug)]
pub struct PanelClientAdapter {
    state: AdapterState,
}

impl PanelClientAdapter {
    pub fn new() -> Self {
        Self {
            state: AdapterState::new("panel"),
        }
    }
}

impl Default for PanelClientAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceClient for PanelClientAdapter {
    fn surface_name(&self) -> &'static str {
        self.state.surface
    }

    fn is_connected(&self) -> bool {
        self.state.connected
    }

    fn last_seq(&self) -> u64 {
        self.state.last_seq
    }

    fn disconnect(&mut self) {
        self.state.connected = false;
    }

    fn current_projection(&self) -> Option<&SurfaceProjection> {
        self.state.updates.last()
    }

    fn observed_updates(&self) -> &[SurfaceProjection] {
        &self.state.updates
    }

    fn reconnect<A: UpstreamAuthority>(
        &mut self,
        service: &PersonalAgentService<A>,
        session_id: &str,
    ) -> Result<usize, ServiceError> {
        self.state.reconnect(service, session_id)
    }
}
