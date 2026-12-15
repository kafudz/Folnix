//! Tab navigation: history, directory loading, search, and tab management.

use super::*;

/// Pure history bookkeeping for `navigate_to`: drop any forward entries,
/// then append `target` unless it is already the current entry.
pub(super) fn history_push(history: &mut Vec<PathBuf>, index: &mut usize, target: PathBuf) {
    if *index + 1 < history.len() {
        history.truncate(*index + 1);
    }
    if history.last() != Some(&target) {
        history.push(target);
    }
    *index = history.len().saturating_sub(1);
}

/// Pure sensitivity decision for the Back/Forward/Up toolbar buttons:
/// `(back, forward, up)` enabled flags for a history position.
pub(super) fn nav_sensitivity(
    index: usize,
    history_len: usize,
    current: &Path,
) -> (bool, bool, bool) {
    let back = index > 0;
    let forward = index + 1 < history_len;
    let up = current.parent().is_some() && current != Path::new("/");
    (back, forward, up)
}

/// Pure back/forward step: the new index and entry for `delta` (-1/+1),
/// or `None` at the ends of history.
pub(super) fn history_step(
    history: &[PathBuf],
    index: usize,
    delta: i32,
) -> Option<(usize, PathBuf)> {
    let target = index.checked_add_signed(delta as isize)?;
    history.get(target).map(|path| (target, path.clone()))
}

/// What must happen after a tab closes: the window may have to close,
/// the second pane may have to collapse, or — when the last main-pane
/// tab goes away while the split pane still has tabs — those tabs are
/// promoted into the main pane so no blank pane is left behind.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PaneCollapse {
    None,
    CloseWindow,
    HideSecond,
    PromoteSecond,
}

pub(super) fn collapse_after_close(closed_pane: usize, remaining: [usize; 2]) -> PaneCollapse {
    if remaining == [0, 0] {
        return PaneCollapse::CloseWindow;
    }
    if remaining[closed_pane] != 0 {
        return PaneCollapse::None;
    }
    match closed_pane {
        0 => PaneCollapse::PromoteSecond,
        _ => PaneCollapse::HideSecond,
    }
}

impl BrowserPage {
    pub(crate) fn navigate_to(&self, target: PathBuf, record_history: bool) {
        let target = resolve_path_for(&self.path.borrow(), &target);
        let metadata = match fs::metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) => {
                crate::dialogs::show_error(
                    Some(&self.window),
                    &format!("Cannot open {}: {error}", target.display()),
                );
                return;
            }
        };
        if !metadata.is_dir() {
            launch_path(Some(&self.window), &target);
            return;
        }

        self.cancel_scan();
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        *self.path.borrow_mut() = target.clone();
        self.apply_folder_view_mode(&target);
        self.search_mode.set(false);
        self.search_pattern.borrow_mut().take();
        *self.status_extra.borrow_mut() = None;
        if self.is_active.get() {
            self.sync_location();
            self.update_disk_space();
            if let Some(main) = self.main_window() {
                main.sync_sidebar_selection();
            }
        }

        if record_history {
            let mut history = self.history.borrow_mut();
            let mut index = self.history_index.get();
            history_push(&mut history, &mut index, target.clone());
            self.history_index.set(index);
        }
        // Refresh Back/Forward/Up sensitivity on every navigation. This
        // used to happen only on tab switch, leaving the buttons stuck
        // disabled after the first folder was opened.
        if self.is_active.get() {
            if let Some(main) = self.main_window() {
                main.update_navigation_buttons();
            }
        }
        self.update_title();
        self.load_directory(target, generation);
    }

    pub(crate) fn load_directory(&self, directory: PathBuf, generation: u64) {
        self.clear_models();
        self.set_status("Loading…");
        self.watch_directory(&directory);
        let token = ScanCancellation::default();
        *self.cancel.borrow_mut() = Some(token.clone());
        let hidden = if self.hidden.get() {
            let mut filter = HiddenFilter::default();
            filter.set(true);
            filter
        } else {
            HiddenFilter::default()
        };
        let sort = self.sort.get();
        let page = self.clone();
        let directory_for_error = directory.clone();
        let (sender, receiver) = async_channel::unbounded();
        spawn_forwarder(receiver, move |result: Result<DirectoryScan, ScanError>| {
            if page.generation.get() != generation || token2_cancelled(&page) {
                return false;
            }
            match result {
                Ok(scan) => {
                    let count = scan.entries.len();
                    page.apply_entries(scan.entries, None);
                    if count == 0 {
                        page.set_status("Empty folder");
                    }
                }
                Err(ScanError::Cancelled) => {}
                Err(ScanError::Io(error)) => {
                    page.set_status(&format!("Cannot read folder: {error}"));
                    crate::dialogs::show_error(
                        Some(&page.window),
                        &format!("Cannot read {}: {error}", directory_for_error.display()),
                    );
                }
            }
            false
        });
        thread::spawn(move || {
            let result = scan_directory(&directory, hidden, sort, &token);
            let _ = sender.send_blocking(result);
        });
    }

    pub(crate) fn start_search(&self, pattern: String) {
        let pattern = pattern.trim().to_owned();
        if pattern.is_empty() {
            self.reload();
            return;
        }
        self.cancel_scan();
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.search_mode.set(true);
        // Don't live-watch while showing aggregated search results.
        self.stop_directory_watch();
        *self.search_pattern.borrow_mut() = Some(pattern.clone());
        self.clear_models();
        self.set_status(&format!("Searching for “{pattern}”…"));
        self.update_title();

        let root = self.path.borrow().clone();
        let token = ScanCancellation::default();
        *self.cancel.borrow_mut() = Some(token.clone());
        let options = SearchOptions {
            pattern,
            case_sensitive: false,
            show_hidden: self.hidden.get(),
            max_depth: 64,
            max_results: 20_000,
            sort: self.sort.get(),
        };
        let page = self.clone();
        let (sender, receiver) = async_channel::unbounded();
        spawn_forwarder(
            receiver,
            move |result: Result<search::SearchOutcome, search::SearchError>| {
                if page.generation.get() != generation || token2_cancelled(&page) {
                    return false;
                }
                match result {
                    Ok(outcome) => {
                        let mut extra = format!(
                            "Search results: {} item(s){}",
                            outcome.entries.len(),
                            if outcome.truncated {
                                " (limit reached)"
                            } else {
                                ""
                            }
                        );
                        if outcome.skipped_errors > 0 {
                            extra.push_str(&format!(" — {} unreadable", outcome.skipped_errors));
                        }
                        page.apply_entries(outcome.entries, Some(extra));
                    }
                    Err(search::SearchError::Cancelled) => {}
                    Err(search::SearchError::InvalidPattern) => {
                        page.set_status("Invalid search pattern")
                    }
                    Err(search::SearchError::Io(error)) => {
                        page.set_status(&format!("Search failed: {error}"))
                    }
                }
                false
            },
        );
        thread::spawn(move || {
            let result = search::search(&root, &options, &token);
            let _ = sender.send_blocking(result);
        });
    }

    pub(crate) fn reload(&self) {
        if self.search_mode.get() {
            if let Some(pattern) = self.search_pattern.borrow().clone() {
                self.start_search(pattern);
            }
        } else {
            let path = self.path.borrow().clone();
            let generation = self.generation.get().wrapping_add(1);
            self.generation.set(generation);
            self.load_directory(path, generation);
        }
    }

    pub(crate) fn go_back(&self) {
        if let Some((index, target)) =
            history_step(&self.history.borrow(), self.history_index.get(), -1)
        {
            self.history_index.set(index);
            self.navigate_to(target, false);
        }
    }

    pub(crate) fn go_forward(&self) {
        if let Some((index, target)) =
            history_step(&self.history.borrow(), self.history_index.get(), 1)
        {
            self.history_index.set(index);
            self.navigate_to(target, false);
        }
    }

    pub(crate) fn go_up(&self) {
        let parent = self.path.borrow().parent().map(Path::to_path_buf);
        if let Some(parent) = parent {
            self.navigate_to(parent, true);
        }
    }
}

pub(crate) fn token2_cancelled(page: &BrowserPage) -> bool {
    page.cancel
        .borrow()
        .as_ref()
        .map(ScanCancellation::is_cancelled)
        .unwrap_or(false)
}

impl MainWindow {
    pub(crate) fn active_page(&self) -> Option<BrowserPage> {
        if self.active_second.get() {
            if let Some(page) = self.panes[1].current_page() {
                return Some(page);
            }
        }
        self.panes[0].current_page()
    }

    /// Open `path` in the other pane, enabling the dual-pane view if it
    /// was hidden. Called from the "Open in New Pane" context menus.
    pub(crate) fn open_in_new_pane(&self, path: &Path, from_second: bool) {
        if !self.dual.get() {
            self.show_second_pane();
        }
        self.add_tab_to(path.to_path_buf(), !from_second);
    }

    /// Show the second pane (positioning the divider at the remembered
    /// ratio, or the middle on first use).
    pub(crate) fn show_second_pane(&self) {
        self.dual.set(true);
        self.panes[1].notebook.set_visible(true);
        self.apply_split_position();
        // Re-apply after layout allocates the now-visible second pane
        // (the first measurement only saw the hidden pane's width).
        let this = self.clone();
        glib::idle_add_local_once(move || this.apply_split_position());
        if !self.panes[1].is_empty() {
            self.on_page_switch_pane(true);
        }
    }

    /// Set the divider from the remembered ratio, clamped so neither pane
    /// can collapse entirely.
    fn apply_split_position(&self) {
        let width = self.split_pane.allocated_width();
        if width <= 0 {
            return;
        }
        let target = (f64::from(width) * clamp_split_ratio(self.split_ratio.get())).round() as i32;
        if self.split_pane.position() != target {
            self.split_pane.set_position(target);
        }
    }

    /// Collapse the second pane without discarding its tabs.
    pub(crate) fn hide_second_pane(&self) {
        self.dual.set(false);
        self.panes[1].notebook.set_visible(false);
        self.active_second.set(false);
        self.on_page_switch_pane(false);
    }

    /// Close the second pane and all of its tabs, returning to a single
    /// pane. Exposed by the pane close button and context menu.
    pub(crate) fn close_second_pane(&self) {
        loop {
            let page = self.panes[1].pages.borrow().last().cloned();
            let Some(page) = page else { break };
            self.close_page(&page);
        }
        if self.dual.get() {
            self.hide_second_pane();
        }
    }

    /// Toggle dual-pane visibility from the main menu. Opening the
    /// second pane seeds it with a tab on the active folder.
    pub(crate) fn toggle_second_pane(&self) {
        if self.dual.get() {
            self.hide_second_pane();
            return;
        }
        let start = self
            .active_page()
            .map(|page| page.path.borrow().clone())
            .unwrap_or_else(home_dir);
        self.show_second_pane();
        if self.panes[1].is_empty() {
            self.add_tab_to(start, true);
        } else {
            self.on_page_switch_pane(true);
        }
    }

    /// The active page of the pane opposite `from_second`.
    fn other_pane_page(&self, from_second: bool) -> Option<BrowserPage> {
        self.pane(!from_second).current_page()
    }

    /// Copy (or move, for `cut`) the source page's selection into the
    /// other pane's current folder. Backs the context-menu
    /// "Copy/Move to Other Pane" actions; drag-and-drop between panes
    /// goes through the usual drop handling instead.
    pub(crate) fn copy_move_to_other_pane(&self, source: BrowserPage, cut: bool) {
        if !self.dual.get() {
            return;
        }
        let Some(from_index) = self.pane_index_of(&source.root) else {
            return;
        };
        let paths = source.selected_paths();
        if paths.is_empty() {
            return;
        }
        let Some(destination_page) = self.other_pane_page(from_index == 1) else {
            return;
        };
        let destination = destination_page.path.borrow().clone();
        if !destination.is_dir() {
            source.set_status(&format!("{} is not a folder", destination.display()));
            return;
        }
        source.transfer_paths_to(destination, paths, !cut);
    }

    /// Idempotent dual-pane setter for the Preferences checkbox,
    /// which applies one value to every open window.
    pub(crate) fn set_dual_pane(&self, enabled: bool) {
        if enabled != self.dual.get() {
            self.toggle_second_pane();
        }
    }

    pub(crate) fn open_path(&self, path: &Path, new_tab: bool) {
        let path = resolve_path(path);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {
                if new_tab || self.active_page().is_none() {
                    self.add_tab(path);
                } else if let Some(page) = self.active_page() {
                    page.navigate_to(path, true);
                }
            }
            Ok(_) => launch_path(Some(&self.window), &path),
            Err(error) => crate::dialogs::show_error(
                Some(&self.window),
                &format!("Cannot open {}: {error}", path.display()),
            ),
        }
    }

    pub(crate) fn add_tab(&self, path: PathBuf) {
        self.add_tab_to(path, false);
    }

    pub(crate) fn add_tab_to(&self, path: PathBuf, second: bool) {
        let pane = self.pane(second).clone();
        let index = pane.len();
        let page = BrowserPage::new(
            self.state.clone(),
            self.window.clone(),
            self.status.clone(),
            self.disk_status.clone(),
            self.disk_bar.clone(),
            self.transfer_bar.clone(),
            self.transfer_card.clone(),
            self.transfer_title.clone(),
            self.transfer_detail.clone(),
            self.location.clone(),
            path.clone(),
        );
        let tab_label = gtk::Box::new(Orientation::Horizontal, 4);
        let tab_icon = gtk::Image::from_icon_name(Some("folder"), IconSize::Menu);
        tab_label.pack_start(&tab_icon, false, false, 0);
        let title = page.tab_label.clone();
        tab_label.pack_start(&title, true, true, 0);
        let close = Button::from_icon_name(Some("window-close-symbolic"), IconSize::Menu);
        close.set_relief(ReliefStyle::None);
        close.set_focus_on_click(false);
        close.set_tooltip_text(Some("Close tab"));
        close.style_context().add_class("flat");
        tab_label.pack_end(&close, false, false, 0);
        tab_label.show_all();

        pane.notebook.append_page(&page.root, Some(&tab_label));
        page.root.show_all();
        // GtkStack drops the pre-map visible-child selection when the page
        // is first shown, so re-apply now that the stack is realized.
        page.apply_view_mode();
        pane.pages.borrow_mut().push(page.clone());
        pane.notebook.set_current_page(Some(index as u32));
        pane.notebook.set_tab_reorderable(&page.root, true);
        pane.sync_tabs_visibility(self.state.config.borrow().show_tabs);

        let this = self.clone();
        let page_for_close = page.clone();
        close.connect_clicked(move |_| {
            this.close_page(&page_for_close);
        });

        page.navigate_to(path, true);
        self.on_page_switch_pane(second);
    }

    pub(crate) fn close_page(&self, page: &BrowserPage) {
        let Some(pane_index) = self.pane_index_of(&page.root) else {
            return;
        };
        let pane = self.panes[pane_index].clone();
        let Some(index) = pane.index_of(&page.root) else {
            return;
        };
        page.cancel_scan();
        page.generation.set(page.generation.get().wrapping_add(1));
        pane.pages.borrow_mut().remove(index);
        pane.notebook.remove_page(Some(index as u32));
        pane.sync_tabs_visibility(self.state.config.borrow().show_tabs);

        let remaining = [self.panes[0].len(), self.panes[1].len()];
        match collapse_after_close(pane_index, remaining) {
            PaneCollapse::CloseWindow => self.window.close(),
            PaneCollapse::HideSecond => {
                self.dual.set(false);
                self.active_second.set(false);
                self.panes[1].notebook.set_visible(false);
                self.on_page_switch_pane(false);
            }
            PaneCollapse::PromoteSecond => self.promote_second_pane_tabs(),
            PaneCollapse::None => self.on_page_switch_pane(self.active_second.get()),
        }
    }

    /// Move every second-pane tab into the main pane (used when the last
    /// main-pane tab closes) so the window never shows a blank pane.
    /// Tab order and the second pane's current tab are preserved.
    fn promote_second_pane_tabs(&self) {
        let (source, target) = (self.panes[1].clone(), self.panes[0].clone());
        let current = source.notebook.current_page().unwrap_or(0) as usize;
        let pages = source.snapshot();
        let labels: Vec<Option<gtk::Widget>> = pages
            .iter()
            .map(|page| source.notebook.tab_label(&page.root))
            .collect();
        for index in (0..pages.len()).rev() {
            source.notebook.remove_page(Some(index as u32));
        }
        source.pages.borrow_mut().clear();
        for (page, label) in pages.iter().zip(labels.iter()) {
            target.notebook.append_page(&page.root, label.as_ref());
            target.pages.borrow_mut().push(page.clone());
            target.notebook.set_tab_reorderable(&page.root, true);
            // show() not show_all(): the page was already shown in the
            // other notebook, and show_all() would resurrect descendants
            // that are deliberately hidden (the empty-folder overlay,
            // hidden views). Nothing re-hides them after a move.
            page.root.show();
            page.empty_box.set_visible(page.entries.borrow().is_empty());
        }
        target.sync_tabs_visibility(self.state.config.borrow().show_tabs);
        source.sync_tabs_visibility(self.state.config.borrow().show_tabs);
        self.dual.set(false);
        self.active_second.set(false);
        source.notebook.set_visible(false);
        if current < target.len() {
            target.notebook.set_current_page(Some(current as u32));
        }
        self.on_page_switch_pane(false);
    }

    pub(crate) fn on_page_switch_pane(&self, second: bool) {
        let second = second && self.dual.get() && !self.panes[1].is_empty();
        self.active_second.set(second);
        let active_index = usize::from(second);
        for (pane_index, pane) in self.panes.iter().enumerate() {
            let current = pane.notebook.current_page().unwrap_or(0) as usize;
            for (index, page) in pane.pages.borrow().iter().enumerate() {
                let is_current = pane_index == active_index && index == current;
                page.is_active.set(is_current);
                if is_current {
                    page.sync_location();
                    page.show_status();
                    page.update_title();
                }
            }
        }
        self.sync_sidebar_selection();
        self.update_navigation_buttons();
        self.apply_config_visibility();
    }

    pub(crate) fn update_navigation_buttons(&self) {
        let Some(page) = self.active_page() else {
            self.back.set_sensitive(false);
            self.forward.set_sensitive(false);
            self.up.set_sensitive(false);
            return;
        };
        let history = page.history.borrow();
        let index = page.history_index.get();
        let current = page.path.borrow();
        let (back, forward, up) = nav_sensitivity(index, history.len(), &current);
        self.back.set_sensitive(back);
        self.forward.set_sensitive(forward);
        self.up.set_sensitive(up);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn history_push_appends_and_dedups_current() {
        let mut history = vec![];
        let mut index = 0;
        history_push(&mut history, &mut index, PathBuf::from("/a"));
        history_push(&mut history, &mut index, PathBuf::from("/b"));
        history_push(&mut history, &mut index, PathBuf::from("/b"));
        assert_eq!(history, paths(&["/a", "/b"]));
        assert_eq!(index, 1);
    }

    #[test]
    fn history_push_truncates_forward_entries() {
        let mut history = paths(&["/a", "/b", "/c"]);
        let mut index = 0;
        history_push(&mut history, &mut index, PathBuf::from("/d"));
        assert_eq!(history, paths(&["/a", "/d"]));
        assert_eq!(index, 1);
    }

    #[test]
    fn nav_sensitivity_tracks_history_position() {
        // Single entry: neither direction available, Up available below /.
        assert_eq!(
            nav_sensitivity(0, 1, Path::new("/home/user")),
            (false, false, true)
        );
        // End of a longer history: Back only.
        assert_eq!(
            nav_sensitivity(2, 3, Path::new("/home/user/docs")),
            (true, false, true)
        );
        // Middle: both directions.
        assert_eq!(
            nav_sensitivity(1, 3, Path::new("/home/user/docs")),
            (true, true, true)
        );
        // At the root nothing is available.
        assert_eq!(nav_sensitivity(0, 1, Path::new("/")), (false, false, false));
    }

    #[test]
    fn clamp_split_ratio_bounds_panes() {
        assert_eq!(clamp_split_ratio(0.5), 0.5);
        assert_eq!(clamp_split_ratio(0.0), 0.15);
        assert_eq!(clamp_split_ratio(1.0), 0.85);
        assert_eq!(clamp_split_ratio(-3.0), 0.15);
        assert_eq!(clamp_split_ratio(f64::NAN), 0.5);
    }

    #[test]
    fn clamped_menu_origin_keeps_popup_inside_window() {
        // Right-aligned under the button, inside a roomy window.
        assert_eq!(
            clamped_menu_origin(1200, 40, 260, 300, 1300, 800),
            (940, 40)
        );
        // Window narrower than the menu: pin to the left edge.
        assert_eq!(clamped_menu_origin(190, 40, 260, 300, 200, 800), (0, 40));
        // Button hard against the right edge.
        assert_eq!(
            clamped_menu_origin(1300, 40, 260, 300, 1300, 800),
            (1040, 40)
        );
        // Menu taller than the remaining space: pull up to fit.
        assert_eq!(
            clamped_menu_origin(1200, 600, 260, 300, 1300, 800),
            (940, 500)
        );
        // Menu taller than the whole window: pin to the top.
        assert_eq!(clamped_menu_origin(1200, 40, 260, 900, 1300, 800), (940, 0));
    }

    #[test]
    fn clamped_menu_right_aligns_inside_window() {
        // Button at the window's right edge: menu right edge there too.
        assert_eq!(clamped_menu_right(1290, 265, 1300), 1290);
        // Button past the window edge (should not happen): clamp in.
        assert_eq!(clamped_menu_right(1400, 265, 1300), 1300);
        // Narrow window, button near the left: push right just enough
        // that a menu_w-wide menu fits starting at x=0.
        assert_eq!(clamped_menu_right(60, 265, 740), 265);
        // Menu wider than the window: no placement fits; keep at edge.
        assert_eq!(clamped_menu_right(60, 900, 740), 60);
        assert_eq!(clamped_menu_right(-5, 265, 1300), 265);
    }

    #[test]
    fn disk_used_fraction_clamps() {
        assert_eq!(crate::format::disk_used_fraction(0, 100), 1.0);
        assert_eq!(crate::format::disk_used_fraction(100, 100), 0.0);
        assert_eq!(crate::format::disk_used_fraction(25, 100), 0.75);
        assert_eq!(crate::format::disk_used_fraction(0, 0), 0.0);
        assert_eq!(crate::format::disk_used_fraction(200, 100), 0.0);
    }

    #[test]
    fn collapse_after_close_covers_every_case() {
        // Nothing left anywhere: close the window.
        assert_eq!(collapse_after_close(0, [0, 0]), PaneCollapse::CloseWindow);
        assert_eq!(collapse_after_close(1, [0, 0]), PaneCollapse::CloseWindow);
        // Last main-pane tabs gone but the split pane has tabs: promote
        // them instead of leaving a blank main pane behind.
        assert_eq!(collapse_after_close(0, [0, 2]), PaneCollapse::PromoteSecond);
        assert_eq!(collapse_after_close(0, [0, 1]), PaneCollapse::PromoteSecond);
        // Last split-pane tab gone: collapse back to one pane.
        assert_eq!(collapse_after_close(1, [2, 0]), PaneCollapse::HideSecond);
        assert_eq!(collapse_after_close(1, [1, 0]), PaneCollapse::HideSecond);
        // The closed pane still has tabs: nothing special.
        assert_eq!(collapse_after_close(0, [1, 1]), PaneCollapse::None);
        assert_eq!(collapse_after_close(0, [1, 0]), PaneCollapse::None);
        assert_eq!(collapse_after_close(1, [1, 1]), PaneCollapse::None);
        assert_eq!(collapse_after_close(1, [0, 1]), PaneCollapse::None);
    }

    /// Drive a real MainWindow through the dual-pane lifecycle:
    /// open the second pane, hide/show it, copy and move between
    /// panes, promote on last-main-tab close, collapse on
    /// close-second-pane. Skipped without a display (headless CI);
    /// the xvfb smoke job runs it explicitly.
    #[test]
    fn dual_pane_open_transfer_promote_and_collapse() {
        // Serialized with the dnd GTK test (see crate::GTK_TEST_LOCK):
        // gtk-rs panics if GTK is initialised from two threads, so
        // whichever test loses the race skips its GTK assertions.
        let _guard = crate::GTK_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !crate::gtk_test_claim() || gtk::init().is_err() {
            return;
        }
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

        // Redirect config/data/home into a scratch tree: constructing
        // AppState loads (and writes defaults for) the profile config.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pcmanfm-rs-dual-pane-test-{}-{stamp}",
            std::process::id()
        ));
        let work = root.join("work");
        let subdir = work.join("subdir");
        fs::create_dir_all(&subdir).unwrap();
        fs::create_dir_all(root.join("runtime")).unwrap();
        fs::write(work.join("alpha.txt"), b"a").unwrap();
        fs::write(work.join("gamma.txt"), b"g").unwrap();
        fs::write(subdir.join("beta.txt"), b"b").unwrap();

        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_RUNTIME_DIR",
            "HOME",
        ]
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
        // SAFETY of env mutation: no other test reads these variables
        // concurrently (all other tests use explicit temp paths).
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("XDG_RUNTIME_DIR", root.join("runtime"));
        std::env::set_var("HOME", root.join("home"));

        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let app_id = format!("org.pcmanfm.RsDualTest{}", std::process::id());
            let app = gtk::Application::builder()
                .application_id(&app_id)
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            // Emit startup so adding windows is not a GTK critical.
            let _ = app.register(gio::Cancellable::NONE);
            let options = crate::cli::CliOptions::default();
            let state = AppState::new(app, &options);
            let window = MainWindow::new(state.clone());
            state.windows.borrow_mut().push(window.clone());

            // Pump the main context (scans and transfer completions
            // are delivered through it) until `cond` holds.
            let pump_until = |cond: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !cond() {
                    let context = glib::MainContext::default();
                    while context.pending() {
                        context.iteration(false);
                    }
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for async UI work"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let page_path = |page: &BrowserPage| page.path.borrow().clone();
            let select_named = |page: &BrowserPage, name: &str| {
                pump_until(&|| {
                    page.entries
                        .borrow()
                        .iter()
                        .any(|entry| entry.path.file_name().is_some_and(|n| n == name))
                });
                let index = page
                    .entries
                    .borrow()
                    .iter()
                    .position(|entry| entry.path.file_name().is_some_and(|n| n == name))
                    .unwrap();
                let tree_path = gtk::TreePath::from_indicesv(&[index as i32]);
                page.icon_view.select_path(&tree_path);
                page.list_view.selection().select_path(&tree_path);
            };

            // Single pane to start.
            window.open_path(&work, false);
            assert_eq!(window.panes[0].len(), 1);
            assert_eq!(window.panes[1].len(), 0);
            assert!(!window.dual.get());
            assert_eq!(window.all_pages().len(), 1);
            assert!(window.reload.is_visible(), "reload toolbar button shown");
            // Toolbar side-pane toggle flips the sidebar visibility.
            assert!(window.side_pane_toggle.is_active());
            // Emitting "clicked" flips the toggle (its class handler)
            // before our handler reads is_active(), like a real click.
            window.side_pane_toggle.emit_by_name::<()>("clicked", &[]);
            assert!(!window.side_pane_toggle.is_active());
            assert!(!window.sidebar_box.is_visible());
            window.side_pane_toggle.emit_by_name::<()>("clicked", &[]);
            assert!(window.side_pane_toggle.is_active());
            assert!(window.sidebar_box.is_visible());
            // The rectangular search bar lives in the sidebar,
            // above the places list (no popover/button any more).
            assert_eq!(
                window.search_entry.parent(),
                Some(window.sidebar_box.clone().upcast::<gtk::Widget>())
            );

            // Open subdir in the second pane.
            window.open_in_new_pane(&subdir, false);
            assert!(window.dual.get());
            assert_eq!(window.panes[0].len(), 1);
            assert_eq!(window.panes[1].len(), 1);
            assert_eq!(window.all_pages().len(), 2);
            assert_eq!(page_path(&window.panes[1].snapshot()[0]), subdir);
            let active = window.active_page().expect("active page in new pane");
            assert_eq!(page_path(&active), subdir);

            // Toggle hides without discarding tabs, then shows again.
            window.toggle_second_pane();
            assert!(!window.dual.get());
            assert_eq!(window.panes[1].len(), 1);
            // The Preferences checkbox path: setting the state it
            // already is in is a no-op; setting the other toggles.
            window.set_dual_pane(false);
            assert!(!window.dual.get());
            window.set_dual_pane(true);
            assert!(window.dual.get());
            assert_eq!(window.panes[1].len(), 1);

            // Copy alpha.txt from pane 1 into pane 2's folder.
            let source = window.panes[0].snapshot()[0].clone();
            select_named(&source, "alpha.txt");
            // The scan updated the disk slider for this folder's device.
            assert!((0.0..=1.0).contains(&window.disk_bar.value()));
            assert!(window.disk_bar.tooltip_text().is_some());

            window.copy_move_to_other_pane(source.clone(), false);
            pump_until(&|| subdir.join("alpha.txt").exists());
            assert!(work.join("alpha.txt").exists(), "copy keeps the source");

            // Move gamma.txt across; the source must be gone.
            select_named(&source, "gamma.txt");
            window.copy_move_to_other_pane(source.clone(), true);
            pump_until(&|| subdir.join("gamma.txt").exists() && !work.join("gamma.txt").exists());

            // Closing the last main-pane tab promotes pane 2's tab
            // instead of leaving a blank main pane.
            let first_page = source.clone();
            window.close_page(&first_page);
            assert!(!window.dual.get());
            assert_eq!(window.panes[0].len(), 1);
            assert_eq!(window.panes[1].len(), 0);
            assert_eq!(page_path(&window.panes[0].snapshot()[0]), subdir);
            assert_eq!(
                page_path(&window.active_page().expect("promoted page active")),
                subdir
            );

            // Reopen the second pane (seeded from the active folder),
            // then close it wholesale.
            window.toggle_second_pane();
            assert!(window.dual.get());
            assert_eq!(window.panes[1].len(), 1);
            window.close_second_pane();
            assert!(!window.dual.get());
            assert_eq!(window.panes[1].len(), 0);
            assert_eq!(window.panes[0].len(), 1);
        }));

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = fs::remove_dir_all(&root);
        if let Err(payload) = run {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn history_step_respects_bounds() {
        let history = paths(&["/a", "/b"]);
        assert_eq!(history_step(&history, 0, -1), None);
        assert_eq!(history_step(&history, 1, 1), None);
        assert_eq!(history_step(&history, 0, 1), Some((1, PathBuf::from("/b"))));
        assert_eq!(
            history_step(&history, 1, -1),
            Some((0, PathBuf::from("/a")))
        );
    }
}
