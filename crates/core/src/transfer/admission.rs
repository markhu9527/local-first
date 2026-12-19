use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub(super) struct Admission {
    connections: Arc<Semaphore>,
}

pub(super) struct Inbound {
    _connection: OwnedSemaphorePermit,
}

impl Admission {
    pub(super) fn new() -> Self {
        Self {
            connections: Arc::new(Semaphore::new(16)),
        }
    }

    pub(super) fn try_connection(&self) -> Option<Inbound> {
        let permit = self.connections.clone().try_acquire_owned().ok()?;
        Some(Inbound {
            _connection: permit,
        })
    }

    #[cfg(test)]
    pub(super) fn free_connections(&self) -> usize {
        self.connections.available_permits()
    }
}
