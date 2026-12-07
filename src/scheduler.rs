//! Scheduling policy contracts: avoid polling loops. GUI integration should use
//! toolkit event sources and bounded worker pools, with cancellation tokens.

use std::time::Duration;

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_budget_is_bounded() {
        let b = WorkBudget::default();
        assert!(b.validate());
        assert!(b.max_items_per_batch <= 128);
        assert!(b.max_elapsed <= Duration::from_millis(8));
    }
}
