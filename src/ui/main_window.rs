//! The `MainWindow` type and its construction.

use super::*;

#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub struct MainWindow {
    pub(super) state: AppState,
    pub(super) window: ApplicationWindow,
    /// Both panes: index 0 is the main pane, index 1 the split pane.
    pub(super) panes: [Pane; 2],
    pub(super) split_pane: gtk::Paned,
    /// Whether the dual-pane view is logically open. Cannot rely on
    /// `notebook2.is_visible()` because `show_all()` un-hides descendants.
    pub(super) dual: Rc<Cell<bool>>,
    /// Divider position as a fraction of the split pane width so the two
    /// panes keep their proportions when the window is resized.
    pub(super) split_ratio: Rc<Cell<f64>>,
    pub(super) split_dragging: Rc<Cell<bool>>,
    pub(super) close_pane: Button,
    pub(super) active_second: Rc<Cell<bool>>,
    pub(super) status: Label,
    pub(super) back: Button,
    pub(super) forward: Button,
    pub(super) up: Button,
    pub(super) location: Entry,
    pub(super) menu_button: Button,
    pub(super) search_entry: SearchEntry,
    pub(super) disk_status: Label,
    pub(super) disk_bar: gtk::LevelBar,
    pub(super) sidebar: TreeView,
    pub(super) sidebar_box: GtkBox,
    pub(super) reload_button: Button,
    pub(super) bookmark_button: Button,
    pub(super) cut_button: Button,
    pub(super) copy_button: Button,
    pub(super) paste_button: Button,
    pub(super) sidebar_store: ListStore,
    pub(super) tree_view: TreeView,
    pub(super) tree_store: gtk::TreeStore,
    pub(super) tree_loaded: Rc<RefCell<std::collections::HashSet<PathBuf>>>,
    pub(super) pane: Paned,
    pub(super) status_bar: GtkBox,
    pub(super) volume_monitor: gio::VolumeMonitor,
    pub(super) transfer_bar: gtk::ProgressBar,
    pub(super) transfer_card: GtkBox,
    pub(super) transfer_cancel_button: Button,
    pub(super) transfer_title: Label,
    pub(super) transfer_detail: Label,
    /// Whether an idle full-window redraw is already queued (coalesces
    /// bursts of size-allocate/visibility changes into one repaint).
    pub(super) redraw_pending: Rc<Cell<bool>>,
}

/// Queue a repaint for `widget` and every descendant widget.
fn queue_draw_tree(widget: &gtk::Widget) {
    widget.queue_draw();
    if let Ok(container) = widget.clone().downcast::<gtk::Container>() {
        for child in container.children() {
            queue_draw_tree(&child);
        }
    }
}

impl MainWindow {
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn for_tests(state: AppState) -> Self {
        Self::new(state)
    }

    pub(super) fn connect_volume_monitor(&self) {
        // Keep this exact monitor instance alive in the window struct:
        // dropping the only reference finalizes it and silently
        // disconnects these handlers, leaving the sidebar stale when
        // devices are plugged/unplugged.
        let monitor = &self.volume_monitor;
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_added(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_removed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Mount| this.rebuild_sidebar()
        };
        monitor.connect_mount_changed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_added(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_removed(r);
        let r = {
            let this = self.clone();
            move |_: &gio::VolumeMonitor, _: &gio::Volume| this.rebuild_sidebar()
        };
        monitor.connect_volume_changed(r);
    }

    /// The pane for `second == false` (main) or `true` (split).
    pub(super) fn pane(&self, second: bool) -> &Pane {
        &self.panes[usize::from(second)]
    }

    /// Which pane (0 or 1) currently holds the page rooted at `root`.
    pub(super) fn pane_index_of(&self, root: &GtkBox) -> Option<usize> {
        self.panes
            .iter()
            .position(|pane| pane.index_of(root).is_some())
    }

    /// Every page in every pane, in pane order.
    pub fn all_pages(&self) -> Vec<BrowserPage> {
        self.panes.iter().flat_map(Pane::snapshot).collect()
    }

    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_expand_tree_first_row(&self) {
        if let Some(iter) = self.tree_store.iter_first() {
            self.expand_tree_row(&iter);
        }
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_tree_children(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(first) = self.tree_store.iter_first() {
            if let Some(child) = self.tree_store.iter_children(Some(&first)) {
                loop {
                    if let Ok(name) = self.tree_store.value(&child, 1).get::<String>() {
                        names.push(name);
                    }
                    if !self.tree_store.iter_next(&child) {
                        break;
                    }
                }
            }
        }
        names
    }

    // --- Hidden test surface (tests/gtk_tests.rs) ---
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_pane_len(&self, second: bool) -> usize {
        self.pane(second).len()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_dual(&self) -> bool {
        self.dual.get()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_toggle_side_pane(&self) {
        self.toggle_side_pane();
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_sidebar_box(&self) -> GtkBox {
        self.sidebar_box.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_search_entry(&self) -> SearchEntry {
        self.search_entry.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_disk_bar(&self) -> gtk::LevelBar {
        self.disk_bar.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_pane_page(&self, second: bool, index: usize) -> Option<BrowserPage> {
        self.pane(second).snapshot().into_iter().nth(index)
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_register(&self, state: &AppState) {
        state.windows.borrow_mut().push(self.clone());
    }

    pub(super) fn apply_config_visibility(&self) {
        let config = self.state.config.borrow();
        let show_side_pane = config.show_side_pane && config.side_pane_mode != SidePaneMode::None;
        // Hide the whole Places box rather than squeezing the paned handle;
        // a 1px-wide pane stayed on screen and swallowed clicks.
        self.sidebar_box.set_visible(show_side_pane);
        self.apply_side_pane_mode();
        if show_side_pane {
            self.pane.set_position(config.side_pane_width);
        }
        self.location.set_visible(config.show_location_bar);
        self.status_bar.set_visible(config.show_statusbar);
        for button in [&self.back, &self.forward, &self.up] {
            button.set_visible(config.show_toolbar);
        }
        for pane in &self.panes {
            pane.sync_tabs_visibility(config.show_tabs);
            for page in pane.snapshot() {
                page.apply_config_visibility();
            }
        }
        drop(config);
        self.queue_layout_redraw();
    }

    /// Repaint the whole widget tree after a layout or visibility change.
    ///
    /// Toggling the side pane, showing the tab bar, or resizing the window
    /// reallocates/remaps large child widgets without necessarily changing
    /// the X window geometry. Compositors that only refresh damaged pixmap
    /// regions can leave old pixels behind (a "window trail") when they miss
    /// the implied damage. Queueing one coalesced idle redraw of the complete
    /// tree makes the toolkit paint and report the new layout explicitly.
    pub(super) fn queue_layout_redraw(&self) {
        if self.redraw_pending.replace(true) {
            return;
        }
        let this = self.clone();
        glib::idle_add_local_once(move || {
            this.redraw_pending.set(false);
            if !this.window.is_realized() {
                return;
            }
            let root: gtk::Widget = this.window.clone().upcast();
            queue_draw_tree(&root);
        });
    }

    pub(super) fn show_search(&self) {
        // The search field lives in the side pane; if the pane is
        // hidden, bring it back so Ctrl+F always lands somewhere.
        if !self.sidebar_box.is_visible() {
            self.state.config.borrow_mut().show_side_pane = true;
            self.state.save_config();
            self.apply_config_visibility();
        }
        self.search_entry.grab_focus();
        self.search_entry.select_region(0, -1);
    }

    pub(super) fn hide_search(&self) {
        if let Some(page) = self.active_page() {
            page.search_mode.set(false);
            page.search_pattern.borrow_mut().take();
            page.update_title();
        }
    }

    pub(super) fn selected_page(&self) -> Option<(BrowserPage, Vec<PathBuf>)> {
        let page = self.active_page()?;
        let paths = page.selected_paths();
        Some((page, paths))
    }
}
