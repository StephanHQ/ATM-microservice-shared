use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Byte-counting semaphore measured in 1 MiB units to keep permit counts
/// bounded (tokio's Semaphore uses u32 internally).
#[derive(Clone)]
pub struct MemBudget {
    sem: Arc<Semaphore>,
}

const UNIT: usize = 1024 * 1024;

impl MemBudget {
    pub fn new(total_bytes: usize) -> Self {
        let units = (total_bytes / UNIT).max(1).min(u32::MAX as usize);
        Self { sem: Arc::new(Semaphore::new(units)) }
    }

    /// Acquire a permit covering `bytes`. Acquiring fewer units than needed is
    /// allowed when the budget is saturated — this is a soft cap that prevents
    /// runaway allocation without risk of deadlock on oversized chunks.
    pub async fn acquire(&self, bytes: usize) -> OwnedSemaphorePermit {
        let units = ((bytes + UNIT - 1) / UNIT).max(1);
        // Cap at currently-available to avoid indefinitely blocking on a chunk
        // larger than the total budget.
        let units = units.min(self.sem.available_permits().max(1));
        self.sem
            .clone()
            .acquire_many_owned(units as u32)
            .await
            .expect("budget semaphore closed")
    }
}
