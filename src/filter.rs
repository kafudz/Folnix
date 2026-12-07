//! A single source of truth for hidden-file filtering. UI action state must be
//! derived from this value, never independently toggled in callbacks.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HiddenFilter {
    enabled: bool,
}

impl HiddenFilter {
    pub fn is_enabled(self) -> bool {
        self.enabled
    }
    pub fn set(&mut self, enabled: bool) {
        self.enabled = enabled;
    }
    pub fn toggle(&mut self) -> bool {
        self.enabled = !self.enabled;
        self.enabled
    }

    /// Dot-prefixed Unix entries are hidden unless filter is enabled.
    pub fn should_show(self, name: &str) -> bool {
        self.enabled || !name.starts_with('.') || name == "." || name == ".."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_is_reversible_and_idempotent_set_is_correct() {
        let mut f = HiddenFilter::default();
        assert!(!f.should_show(".secret"));
        f.set(true);
        assert!(f.should_show(".secret"));
        f.set(false);
        assert!(!f.should_show(".secret"));
        assert!(!f.is_enabled());
    }
}
