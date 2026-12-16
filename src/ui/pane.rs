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

/// Top-left origin (in window coordinates) for a popup menu that
/// must stay inside the window: right-aligned under the hamburger
/// button, clamped so the whole menu fits the window where it can.
pub(crate) fn clamped_menu_origin(
    button_right: i32,
    button_bottom: i32,
    menu_w: i32,
    menu_h: i32,
    window_w: i32,
    window_h: i32,
) -> (i32, i32) {
    let max_x = (window_w - menu_w).max(0);
    let x = (button_right - menu_w).clamp(0, max_x);
    let max_y = (window_h - menu_h).max(0);
    let y = button_bottom.clamp(0, max_y);
    (x, y)
}

/// Right edge (window coords) to anchor a popup menu by, so its
/// right side aligns inside the window regardless of the menu's
/// measured width: at the button's right edge, clamped to the
/// window, or just far enough right that the menu fits at x >= 0.
pub(crate) fn clamped_menu_right(button_right: i32, menu_w: i32, window_w: i32) -> i32 {
    let right = button_right.clamp(0, window_w.max(0));
    if right < menu_w && window_w >= menu_w {
        menu_w
    } else {
        right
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
