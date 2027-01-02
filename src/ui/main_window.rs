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
    pub(super) home_button: Button,
    pub(super) location: Entry,
    pub(super) menu_button: Button,
    pub(super) search_entry: SearchEntry,
    pub(super) disk_status: Label,
    pub(super) disk_bar: gtk::LevelBar,
    pub(super) zoom_slider: gtk::Scale,
    pub(super) sidebar: TreeView,
    pub(super) sidebar_box: GtkBox,
    pub(super) reload_button: Button,
    pub(super) bookmark_button: Button,
    pub(super) cut_button: Button,
    pub(super) copy_button: Button,
    pub(super) paste_button: Button,
    pub(super) new_tab_button: Button,
    pub(super) new_window_button: Button,
    pub(super) side_pane_button: gtk::ToggleButton,
    pub(super) new_pane_button: gtk::ToggleButton,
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
}

impl MainWindow {
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn for_tests(state: AppState) -> Self {
        Self::new(state)
    }

    /// Show the active page's icon size on the status bar slider.
    pub(super) fn sync_zoom_slider(&self) {
        if let Some(page) = self.active_page() {
            self.zoom_slider.set_value(f64::from(page.zoom.get()));
        }
    }

    /// The open tabs and panes as they are now.
    pub(super) fn current_session(&self) -> Session {
        let mut session = Session {
            dual: self.dual.get(),
            show_hidden: self.active_page().is_some_and(|page| page.hidden.get()),
            split_permille: (clamp_split_ratio(self.split_ratio.get()) * 1000.0).round() as u32,
            ..Session::default()
        };
        for (index, pane) in self.panes.iter().enumerate() {
            session.tabs[index] = pane
                .snapshot()
                .iter()
                .map(|page| page.path.borrow().clone())
                .collect();
            session.active[index] = pane.notebook.current_page().unwrap_or(0) as usize;
        }
        session
    }

    /// Reopen saved tabs, skipping folders that no longer exist.
    /// Returns false, opening nothing, if no main-pane tab survives.
    pub(super) fn restore_session(&self, session: &Session) -> bool {
        let usable = |pane: usize| -> (Vec<PathBuf>, usize) {
            let mut tabs = Vec::new();
            let mut active = 0;
            for (index, path) in session.tabs[pane].iter().enumerate() {
                if is_virtual_path(path) || path.is_dir() {
                    if index <= session.active[pane] {
                        active = tabs.len();
                    }
                    tabs.push(path.clone());
                }
            }
            (tabs, active)
        };
        let (main, main_active) = usable(0);
        if main.is_empty() {
            return false;
        }
        for path in main {
            self.add_tab_to(path, false);
        }
        self.panes[0]
            .notebook
            .set_current_page(Some(main_active as u32));
        let (second, second_active) = usable(1);
        if session.dual && !second.is_empty() {
            self.split_ratio.set(clamp_split_ratio(
                f64::from(session.split_permille) / 1000.0,
            ));
            self.show_second_pane();
            for path in second {
                self.add_tab_to(path, true);
            }
            self.panes[1]
                .notebook
                .set_current_page(Some(second_active as u32));
        }
        if session.show_hidden {
            for page in self.all_pages() {
                page.set_hidden(true);
            }
        }
        self.on_page_switch_pane(false);
        true
    }

    /// Record window size, last folder and open tabs, then write the
    /// configuration. Called on close and on quit.
    pub(super) fn save_state(&self) {
        self.state.save_window_state(&self.window);
        let session = self.current_session();
        let last = self.active_page().map(|page| page.path.borrow().clone());
        {
            let mut config = self.state.config.borrow_mut();
            if let Some(path) = last {
                let _ = config.set("ui", "last_folder", &path.to_string_lossy());
            }
            if config.remember_state {
                config.set_session(&session);
            } else {
                config.clear_session();
            }
        }
        self.state.save_config();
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
    pub fn test_zoom_slider(&self) -> gtk::Scale {
        self.zoom_slider.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_session(&self) -> Session {
        self.current_session()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_restore_session(&self, session: &Session) -> bool {
        self.restore_session(session)
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_new_pane_button(&self) -> gtk::ToggleButton {
        self.new_pane_button.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_home_button(&self) -> Button {
        self.home_button.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_new_tab_button(&self) -> Button {
        self.new_tab_button.clone()
    }
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn test_side_pane_button(&self) -> gtk::ToggleButton {
        self.side_pane_button.clone()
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
        self.side_pane_button.set_active(show_side_pane);
        if show_side_pane {
            self.pane.set_position(config.side_pane_width);
        }
        self.location.set_visible(config.show_location_bar);
        self.status_bar.set_visible(config.show_statusbar);
        for button in [&self.back, &self.forward, &self.up, &self.home_button] {
            button.set_visible(config.show_toolbar);
        }
        for pane in &self.panes {
            pane.sync_tabs_visibility(config.show_tabs);
            for page in pane.snapshot() {
                page.apply_config_visibility();
            }
        }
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
