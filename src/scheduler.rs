//! Scheduling policy contracts: avoid polling loops. GUI integration should use
//! toolkit event sources and bounded worker pools, with cancellation tokens.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// Cooperative cancellation token shared between the UI thread (which
/// sets it, e.g. from a Cancel button) and long-running copy/extract
/// workers (which poll it between chunks and abort with
/// `ErrorKind::Interrupted`).
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Whether both are clones of one token.
    pub fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.cancelled, &other.cancelled)
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkBudget {
    pub max_items_per_batch: usize,
    pub max_elapsed: Duration,
}

impl Default for WorkBudget {
    fn default() -> Self {
        Self {
            max_items_per_batch: 128,
            max_elapsed: Duration::from_millis(8),
        }
    }
}

impl WorkBudget {
    pub fn validate(self) -> bool {
        self.max_items_per_batch > 0 && !self.max_elapsed.is_zero()
    }

    /// Clamp a requested batch size to this budget (falling back to the
    /// default 128 for an invalid budget).
    pub fn clamped_batch(self, requested: usize) -> usize {
        if self.validate() {
            requested.clamp(1, self.max_items_per_batch)
        } else {
            128
        }
    }

    /// Batch size for populating a folder view: thumbnails are heavier
    /// per row, so they use a smaller slice of the budget.
    pub fn batch_for_display(self, thumbnail: bool) -> usize {
        self.clamped_batch(if thumbnail {
            24
        } else {
            self.max_items_per_batch
        })
    }

    /// True once a batch has consumed its time slice and should yield
    /// back to the main loop.
    pub fn deadline_exceeded(self, elapsed: Duration) -> bool {
        elapsed >= self.max_elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_token_signals_and_clones_share_state() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        let cloned = token.clone();
        cloned.cancel();
        assert!(token.is_cancelled());
        token.reset();
        assert!(!token.is_cancelled());
    }

    #[test]
    fn default_budget_is_bounded() {
        let b = WorkBudget::default();
        assert!(b.validate());
        assert!(b.max_items_per_batch <= 128);
        assert!(b.max_elapsed <= Duration::from_millis(8));
        assert_eq!(b.clamped_batch(1000), 128);
        assert_eq!(b.clamped_batch(0), 1);
        assert_eq!(b.batch_for_display(true), 24);
        assert_eq!(b.batch_for_display(false), 128);
        assert!(!b.deadline_exceeded(Duration::from_millis(1)));
        assert!(b.deadline_exceeded(Duration::from_millis(100)));
    }
}
