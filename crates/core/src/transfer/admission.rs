use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit};

#[derive(Clone)]
pub(super) struct Admission {
    connections: Arc<Semaphore>,
    decisions: Arc<Semaphore>,
}

pub(super) struct Inbound {
    _connection: OwnedSemaphorePermit,
    decisions: Arc<Semaphore>,
}

impl Admission {
    pub(super) fn new() -> Self {
        Self {
            connections: Arc::new(Semaphore::new(16)),
            decisions: Arc::new(Semaphore::new(8)),
        }
    }

    pub(super) fn try_connection(&self) -> Option<Inbound> {
        let permit = self.connections.clone().try_acquire_owned().ok()?;
        Some(Inbound {
            _connection: permit,
            decisions: self.decisions.clone(),
        })
    }

    #[cfg(test)]
    pub(super) fn free_connections(&self) -> usize {
        self.connections.available_permits()
    }

    #[cfg(test)]
    pub(super) fn free_decisions(&self) -> usize {
        self.decisions.available_permits()
    }
}

impl Inbound {
    pub(super) fn try_decision(&self) -> Option<SemaphorePermit<'_>> {
        self.decisions.try_acquire().ok()
    }
}
