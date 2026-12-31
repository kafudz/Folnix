//! Pane bookkeeping and popup-placement helpers shared across the
//! window modules: the notebook+pages pair for one side of the
//! window, split-ratio clamping, and menu clamping inside the window.

use super::*;

/// Clamp a remembered split ratio so neither pane can vanish; a NaN
/// ratio (never expected, but cheap to survive) falls back to halves.
pub(crate) fn clamp_split_ratio(ratio: f64) -> f64 {
    if ratio.is_nan() {
        0.5
    } else {
        ratio.clamp(0.15, 0.85)
    }
}

/// One side of the window: a tabbed notebook plus the pages in it.
/// Both panes share this type so tab operations are written once and
/// cannot accidentally apply to only the first pane.
#[derive(Clone)]
pub(super) struct Pane {
    pub(super) notebook: Notebook,
    pub(super) pages: Rc<RefCell<Vec<BrowserPage>>>,
}

impl Pane {
    pub(super) fn new(notebook: Notebook) -> Self {
        Self {
            notebook,
            pages: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pages.borrow().is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.pages.borrow().len()
    }

    /// Snapshot of the pages, safe to iterate while handlers mutate the list.
    pub(super) fn snapshot(&self) -> Vec<BrowserPage> {
        self.pages.borrow().clone()
    }

    pub(super) fn current_page(&self) -> Option<BrowserPage> {
        let index = self.notebook.current_page()? as usize;
        self.pages.borrow().get(index).cloned()
    }

    pub(super) fn index_of(&self, root: &GtkBox) -> Option<usize> {
        self.pages
            .borrow()
            .iter()
            .position(|page| &page.root == root)
    }

    pub(super) fn sync_tabs_visibility(&self, show_tabs: bool) {
        self.notebook.set_show_tabs(show_tabs || self.len() > 1);
    }
}
